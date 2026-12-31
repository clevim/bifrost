//! Teste de integração da sinalização (tudo em 127.0.0.1).

mod comum;

use std::sync::Arc;
use std::time::Duration;

use bifrost_core::proto::{DoCliente, DoServidor, Papel, Rota};
use bifrost_server::access::{Identidade, SemVerificacao};
use bifrost_server::config::{ConfigRepasse, ConfigSinal};
use comum::{entrar, entrar_msg, Cliente, Recebido, Servidor};

fn dono() -> Identidade {
    Identidade {
        sujeito: "dev".into(),
        email: None,
    }
}

async fn servidor() -> Servidor {
    Servidor::subir(ConfigSinal::default(), Arc::new(SemVerificacao), None).await
}

#[tokio::test]
async fn convite_valido_entra_invalido_recusado() {
    let s = servidor().await;
    let a = s.estado.criar_sala(&dono()).unwrap();
    let b = s.estado.criar_sala(&dono()).unwrap();

    // Válido.
    let mut ok = entrar(
        s.addr,
        None,
        &a.sala,
        &a.convite_espectador,
        Papel::Espectador,
        "ana",
    )
    .await;
    assert!(ok.id.is_some());

    // Casos recusados: lixo, convite de outra sala, papel trocado, sala inexistente.
    let casos = [
        (a.sala.clone(), "lixo.lixo".to_string(), Papel::Espectador),
        (
            a.sala.clone(),
            b.convite_espectador.clone(),
            Papel::Espectador,
        ),
        (a.sala.clone(), a.convite_espectador.clone(), Papel::Emissor),
        (
            "nao-existe".to_string(),
            a.convite_espectador.clone(),
            Papel::Espectador,
        ),
    ];
    for (sala, convite, papel) in casos {
        let mut c = Cliente::conectar(s.addr, None).await;
        c.mandar(&entrar_msg(&sala, &convite, papel, "x")).await;
        match c.receber(Duration::from_secs(5)).await {
            Recebido::Msg(DoServidor::Recusado { motivo }) => {
                assert!(!motivo.is_empty());
            }
            outro => panic!("esperava recusado para {sala}/{papel:?}, veio {outro:?}"),
        }
        assert_eq!(c.esperar_fechar().await, Some(1008));
    }

    // Sem entrar, outras mensagens derrubam a conexão.
    let mut c = Cliente::conectar(s.addr, None).await;
    c.mandar(&DoCliente::PedirChave).await;
    assert_eq!(c.esperar_fechar().await, Some(1008));

    // A conexão boa continua viva.
    ok.mandar(&DoCliente::Ping).await;
    ok.esperar(|m| *m == DoServidor::Pong).await;
    s.parar().await;
}

#[tokio::test]
async fn json_quebrado_derruba_so_aquela_conexao() {
    let s = servidor().await;
    let sala = s.estado.criar_sala(&dono()).unwrap();
    let mut e = entrar(
        s.addr,
        None,
        &sala.sala,
        &sala.convite_emissor,
        Papel::Emissor,
        "emissor",
    )
    .await;
    let mut v = entrar(
        s.addr,
        None,
        &sala.sala,
        &sala.convite_espectador,
        Papel::Espectador,
        "vê",
    )
    .await;
    let vid = v.id.unwrap();
    e.esperar(|m| matches!(m, DoServidor::Entrou { quem, .. } if *quem == vid))
        .await;

    // JSON quebrado ainda antes de entrar.
    let mut ruim = Cliente::conectar(s.addr, None).await;
    ruim.mandar_texto("{\"t\":\"entrar\",").await;
    assert_eq!(ruim.esperar_fechar().await, Some(1007));

    // JSON quebrado de quem já está na sala: só ele cai, e os outros veem `saiu`.
    v.mandar_texto("isso não é json").await;
    assert_eq!(v.esperar_fechar().await, Some(1007));
    e.esperar(|m| matches!(m, DoServidor::Saiu { quem } if *quem == vid))
        .await;

    // Tipo desconhecido e binário também.
    let mut c = entrar(
        s.addr,
        None,
        &sala.sala,
        &sala.convite_espectador,
        Papel::Espectador,
        "c",
    )
    .await;
    c.mandar_texto(r#"{"t":"nao_existe"}"#).await;
    assert_eq!(c.esperar_fechar().await, Some(1007));

    // O servidor segue de pé.
    e.mandar(&DoCliente::Ping).await;
    e.esperar(|m| *m == DoServidor::Pong).await;
    let resp = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("http://{}/saude", s.addr))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    s.parar().await;
}

#[tokio::test]
async fn mensagens_nao_vazam_entre_salas() {
    let s = servidor().await;
    let s1 = s.estado.criar_sala(&dono()).unwrap();
    let s2 = s.estado.criar_sala(&dono()).unwrap();
    let mut e1 = entrar(
        s.addr,
        None,
        &s1.sala,
        &s1.convite_emissor,
        Papel::Emissor,
        "e1",
    )
    .await;
    let mut v1 = entrar(
        s.addr,
        None,
        &s1.sala,
        &s1.convite_espectador,
        Papel::Espectador,
        "v1",
    )
    .await;
    let mut e2 = entrar(
        s.addr,
        None,
        &s2.sala,
        &s2.convite_emissor,
        Papel::Emissor,
        "e2",
    )
    .await;
    let mut v2 = entrar(
        s.addr,
        None,
        &s2.sala,
        &s2.convite_espectador,
        Papel::Espectador,
        "v2",
    )
    .await;
    let (e1id, v1id, e2id) = (e1.id.unwrap(), v1.id.unwrap(), e2.id.unwrap());

    // Esvazia as mensagens de entrada.
    let _ = e1.drenar(Duration::from_millis(300)).await;
    let _ = v1.drenar(Duration::from_millis(100)).await;
    let ve2 = e2.drenar(Duration::from_millis(100)).await;
    // e2 só ouviu falar de v2.
    assert!(ve2.iter().all(|m| match m {
        DoServidor::Entrou { quem, .. } => *quem == v2.id.unwrap(),
        _ => true,
    }));
    let _ = v2.drenar(Duration::from_millis(100)).await;

    // v2 tenta mandar SDP, candidato e pedir chave para o emissor da sala 1.
    v2.mandar(&DoCliente::Sdp {
        para: Some(e1id),
        sdp: "v=0 intruso".into(),
    })
    .await;
    v2.mandar(&DoCliente::Candidato {
        para: Some(e1id),
        candidato: "candidate:intruso".into(),
    })
    .await;
    v2.mandar(&DoCliente::PedirChave).await;

    // v1 manda para o emissor da própria sala.
    v1.mandar(&DoCliente::Sdp {
        para: Some(e1id),
        sdp: "v=0 legitimo".into(),
    })
    .await;
    v1.mandar(&DoCliente::PedirChave).await;

    let chegou = e1.drenar(Duration::from_millis(500)).await;
    assert!(chegou.contains(&DoServidor::Sdp {
        de: Some(v1id),
        sdp: "v=0 legitimo".into()
    }));
    assert!(chegou.contains(&DoServidor::PedirChave { de: v1id }));
    assert!(
        !chegou.iter().any(
            |m| matches!(m, DoServidor::Sdp { sdp, .. } if sdp.contains("intruso"))
                || matches!(m, DoServidor::Candidato { .. })
        ),
        "vazou entre salas: {chegou:?}"
    );
    // O pedir_chave de v2 foi para o emissor da sala 2, não da 1.
    let chegou2 = e2.drenar(Duration::from_millis(300)).await;
    assert!(chegou2.contains(&DoServidor::PedirChave { de: v2.id.unwrap() }));
    assert!(!chegou2.iter().any(|m| matches!(m, DoServidor::Sdp { .. })));
    let _ = e2id;
    s.parar().await;
}

#[tokio::test]
async fn rotas_quatro_diretos_e_repasse() {
    let s = servidor().await;
    let sala = s.estado.criar_sala(&dono()).unwrap();
    let mut e = entrar(
        s.addr,
        None,
        &sala.sala,
        &sala.convite_emissor,
        Papel::Emissor,
        "e",
    )
    .await;
    let mut vs = Vec::new();
    for i in 0..5 {
        let mut v = entrar(
            s.addr,
            None,
            &sala.sala,
            &sala.convite_espectador,
            Papel::Espectador,
            &format!("v{i}"),
        )
        .await;
        let rota = v.esperar(|m| matches!(m, DoServidor::Rota { .. })).await;
        let esperada = if i < 4 { Rota::Direto } else { Rota::Repasse };
        assert!(matches!(rota, DoServidor::Rota { rota, .. } if rota == esperada));
        vs.push(v);
    }
    let msgs = e.drenar(Duration::from_millis(500)).await;
    let ultimo_filhos = msgs
        .iter()
        .rev()
        .find_map(|m| match m {
            DoServidor::Filhos { filhos } => Some(filhos.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(ultimo_filhos.len(), 4);
    assert!(msgs.contains(&DoServidor::Rota {
        rota: Rota::Repasse,
        reserva: None
    }));
    // Segundo emissor entra (várias transmissões na mesma sala): os espectadores
    // ficam sabendo e ganham uma rota até ele.
    let mut e2 = entrar(
        s.addr,
        None,
        &sala.sala,
        &sala.convite_emissor,
        Papel::Emissor,
        "e2",
    )
    .await;
    let id_e2 = e2.id.unwrap();
    let m = vs[0]
        .esperar(|m| matches!(m, DoServidor::NoAr { emissor, .. } if *emissor == id_e2))
        .await;
    assert_eq!(
        m,
        DoServidor::NoAr {
            emissor: id_e2,
            nome: "e2".into(),
            camera: false,
        }
    );
    let m = vs[0]
        .esperar(|m| matches!(m, DoServidor::RotaDe { emissor, .. } if *emissor == id_e2))
        .await;
    assert!(
        matches!(m, DoServidor::RotaDe { emissor, rota: Rota::Direto, .. } if emissor == id_e2)
    );
    let filhos_e2 = e2.esperar(|m| matches!(m, DoServidor::Filhos { .. })).await;
    assert!(matches!(filhos_e2, DoServidor::Filhos { filhos } if filhos.len() == 4));
    s.parar().await;
}

#[tokio::test]
async fn varios_emissores_na_mesma_sala() {
    let mut cfg = ConfigSinal::default();
    cfg.limites.max_emissores_por_sala = 2;
    let s = Servidor::subir(cfg, Arc::new(SemVerificacao), None).await;
    let sala = s.estado.criar_sala(&dono()).unwrap();
    let em = |n: &'static str| {
        let (sala, conv) = (sala.sala.clone(), sala.convite_emissor.clone());
        let addr = s.addr;
        async move { entrar(addr, None, &sala, &conv, Papel::Emissor, n).await }
    };
    let mut a = em("Ana").await;
    let id_a = a.id.unwrap();
    // Espectador entra com um emissor no ar: recebe no_ar e rota_de dele.
    let mut v = entrar(
        s.addr,
        None,
        &sala.sala,
        &sala.convite_espectador,
        Papel::Espectador,
        "v",
    )
    .await;
    let id_v = v.id.unwrap();
    let msgs = v.drenar(Duration::from_millis(300)).await;
    assert!(msgs.contains(&DoServidor::NoAr {
        emissor: id_a,
        nome: "Ana".into(),
        camera: false,
    }));
    assert!(msgs.contains(&DoServidor::RotaDe {
        emissor: id_a,
        rota: Rota::Direto,
        reserva: Some(Rota::Repasse)
    }));
    let mut b = em("Bia").await;
    let id_b = b.id.unwrap();
    let msgs = v.drenar(Duration::from_millis(300)).await;
    assert!(msgs.contains(&DoServidor::NoAr {
        emissor: id_b,
        nome: "Bia".into(),
        camera: false,
    }));
    assert!(msgs.iter().any(
        |m| matches!(m, DoServidor::RotaDe { emissor, rota: Rota::Direto, .. } if *emissor == id_b)
    ));
    // Cada emissor tem o espectador como filho.
    for e in [&mut a, &mut b] {
        let f = e.drenar(Duration::from_millis(300)).await;
        assert!(f.contains(&DoServidor::Filhos { filhos: vec![id_v] }));
    }
    // Terceiro emissor passa do limite configurado.
    let mut c = Cliente::conectar(s.addr, None).await;
    c.mandar(&entrar_msg(
        &sala.sala,
        &sala.convite_emissor,
        Papel::Emissor,
        "Caio",
    ))
    .await;
    assert!(matches!(
        c.esperar(|_| true).await,
        DoServidor::Recusado { motivo } if motivo.contains("transmissões demais")
    ));

    // SDP, candidato e pedido de chave vão só para o emissor certo.
    v.mandar(&DoCliente::Sdp {
        para: Some(id_b),
        sdp: "oferta-b".into(),
    })
    .await;
    v.mandar(&DoCliente::PedirChaveDe { emissor: id_b }).await;
    let fb = b.drenar(Duration::from_millis(300)).await;
    assert!(fb.contains(&DoServidor::Sdp {
        de: Some(id_v),
        sdp: "oferta-b".into()
    }));
    assert!(fb.contains(&DoServidor::PedirChave { de: id_v }));
    let fa = a.drenar(Duration::from_millis(200)).await;
    assert!(fa.is_empty(), "o emissor A recebeu o que era do B: {fa:?}");
    // Pedido de chave a outro espectador (não emissor) é ignorado sem derrubar.
    v.mandar(&DoCliente::PedirChaveDe { emissor: id_v }).await;
    // O antigo (sem destino) vai para os dois.
    v.mandar(&DoCliente::PedirChave).await;
    assert!(a
        .drenar(Duration::from_millis(300))
        .await
        .contains(&DoServidor::PedirChave { de: id_v }));
    assert!(b
        .drenar(Duration::from_millis(300))
        .await
        .contains(&DoServidor::PedirChave { de: id_v }));

    // A sai do ar: o espectador recebe fora_do_ar e saiu; B segue no ar.
    a.mandar(&DoCliente::Sair).await;
    let msgs = v.drenar(Duration::from_millis(400)).await;
    assert!(msgs.contains(&DoServidor::ForaDoAr { emissor: id_a }));
    assert!(msgs.contains(&DoServidor::Saiu { quem: id_a }));
    // Quem entra agora só vê B no ar.
    let mut w = entrar(
        s.addr,
        None,
        &sala.sala,
        &sala.convite_espectador,
        Papel::Espectador,
        "w",
    )
    .await;
    let msgs = w.drenar(Duration::from_millis(300)).await;
    let no_ar: Vec<_> = msgs
        .iter()
        .filter(|m| matches!(m, DoServidor::NoAr { .. }))
        .collect();
    assert_eq!(
        no_ar,
        vec![&DoServidor::NoAr {
            emissor: id_b,
            nome: "Bia".into(),
            camera: false,
        }]
    );
    s.parar().await;
}

#[tokio::test]
async fn limites_de_taxa_e_tamanho() {
    let s = servidor().await;
    let sala = s.estado.criar_sala(&dono()).unwrap();
    let mut v = entrar(
        s.addr,
        None,
        &sala.sala,
        &sala.convite_espectador,
        Papel::Espectador,
        "v",
    )
    .await;
    // Rajada acima do limite (100) derruba.
    for _ in 0..300 {
        if v.ws_mandar_ping().await.is_err() {
            break;
        }
    }
    assert_eq!(v.esperar_fechar().await, Some(1008));

    // Mensagem acima de 64 KiB derruba.
    let mut g = entrar(
        s.addr,
        None,
        &sala.sala,
        &sala.convite_espectador,
        Papel::Espectador,
        "g",
    )
    .await;
    let grande = serde_json::to_string(&DoCliente::Sdp {
        para: Some(1),
        sdp: "x".repeat(70 * 1024),
    })
    .unwrap();
    let _ = g.drenar(Duration::from_millis(200)).await;
    let _ = g.ws_mandar_texto_cru(grande).await;
    match g.receber(Duration::from_secs(5)).await {
        Recebido::Fechou(c) => assert_eq!(c, Some(1009)),
        Recebido::Msg(m) => panic!("não devia aceitar: {m:?}"),
        Recebido::Nada => panic!("não fechou"),
    }
    s.parar().await;
}

/// Log do servidor deste teste (o runtime do `#[tokio::test]` roda tudo nesta thread,
/// então o `set_default` pega as tarefas do servidor também).
#[derive(Clone, Default)]
struct Log(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Log {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Log {
    fn instalar(&self) -> tracing::subscriber::DefaultGuard {
        let l = self.clone();
        let sub = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_max_level(tracing::Level::INFO)
            .with_writer(move || l.clone())
            .finish();
        tracing::subscriber::set_default(sub)
    }
    fn texto(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

/// O caso dos logs do app: quem assiste fecha o app (o processo some com o WebSocket
/// aberto, sem `sair` nem Close). Antes o servidor registrava `codigo=1009
/// motivo="erro no websocket"` ("mensagem grande demais"), sem mensagem grande nenhuma.
#[tokio::test]
async fn cliente_que_some_sem_fechar_nao_e_1009() {
    let log = Log::default();
    let _g = log.instalar();
    let s = servidor().await;
    let sala = s.estado.criar_sala(&dono()).unwrap();
    let mut a = entrar(
        s.addr,
        None,
        &sala.sala,
        &sala.convite_espectador,
        Papel::Espectador,
        "fica",
    )
    .await;
    let b = entrar(
        s.addr,
        None,
        &sala.sala,
        &sala.convite_espectador,
        Papel::Espectador,
        "some",
    )
    .await;
    let id_b = b.id.unwrap();
    // Some: o TCP fecha sem o Close do WebSocket (como o processo que morre).
    drop(b);
    a.esperar(|m| matches!(m, DoServidor::Saiu { quem } if *quem == id_b))
        .await;
    // Saída educada (`sair` + Close) não deixa nada no log.
    a.mandar(&DoCliente::Sair).await;
    assert_eq!(a.esperar_fechar().await, Some(1000));
    tokio::time::sleep(Duration::from_millis(100)).await;
    let t = log.texto();
    assert!(!t.contains("1009"), "log:\n{t}");
    assert_eq!(
        t.matches("conexão caiu sem fechamento").count(),
        1,
        "log:\n{t}"
    );
    assert!(t.contains("o cliente sumiu sem fechar"), "log:\n{t}");
    assert!(!t.contains("conexão encerrada"), "log:\n{t}");
    s.parar().await;
}

#[tokio::test]
async fn sala_apagada_derruba_e_invalida_convites() {
    let s = servidor().await;
    let sala = s.estado.criar_sala(&dono()).unwrap();
    let mut v = entrar(
        s.addr,
        None,
        &sala.sala,
        &sala.convite_espectador,
        Papel::Espectador,
        "v",
    )
    .await;
    s.estado.apagar_sala(&dono(), &sala.sala).unwrap();
    assert_eq!(v.esperar_fechar().await, Some(1008));
    let mut c = Cliente::conectar(s.addr, None).await;
    c.mandar(&entrar_msg(
        &sala.sala,
        &sala.convite_espectador,
        Papel::Espectador,
        "x",
    ))
    .await;
    assert!(matches!(
        c.esperar(|_| true).await,
        DoServidor::Recusado { .. }
    ));
    assert_eq!(s.estado.numero_de_salas(), 0);
    s.parar().await;
}

/// O direto que não conecta (o espectador refaz a oferta) vira repasse na terceira.
#[tokio::test]
async fn direto_que_nao_conecta_vai_para_o_repasse() {
    let (repasse, _laco) = bifrost_server::repasse::Repasse::iniciar(ConfigRepasse {
        escuta: "127.0.0.1:0".parse().unwrap(),
        stun: None,
        ..Default::default()
    })
    .await
    .unwrap();
    let s = Servidor::subir(
        ConfigSinal::default(),
        Arc::new(SemVerificacao),
        Some(repasse),
    )
    .await;
    let sala = s.estado.criar_sala(&dono()).unwrap();
    let (id, convite) = (&sala.sala, &sala.convite_emissor);
    let mut e = entrar(s.addr, None, id, convite, Papel::Emissor, "e").await;
    let eid = e.id.unwrap();
    let convite = &sala.convite_espectador;
    let mut v = entrar(s.addr, None, id, convite, Papel::Espectador, "v").await;
    let vid = v.id.unwrap();
    for _ in 0..3 {
        v.mandar(&DoCliente::Sdp {
            para: Some(eid),
            sdp: "x".into(),
        })
        .await;
    }
    v.esperar(
        |m| matches!(m, DoServidor::RotaDe { emissor, rota: Rota::Repasse, .. } if *emissor == eid),
    )
    .await;
    // O emissor recebe só as duas primeiras, perde o filho direto e é chamado ao repasse.
    let msgs = e.drenar(Duration::from_millis(500)).await;
    let ofertas = msgs
        .iter()
        .filter(|m| matches!(m, DoServidor::Sdp { de, .. } if *de == Some(vid)))
        .count();
    assert_eq!(ofertas, 2);
    assert!(msgs.contains(&DoServidor::Filhos { filhos: vec![] }));
    assert!(msgs.contains(&DoServidor::Rota {
        rota: Rota::Repasse,
        reserva: None
    }));
    s.parar().await;
}

/// Ajudantes só deste arquivo.
trait Cru {
    async fn ws_mandar_ping(&mut self) -> Result<(), ()>;
    async fn ws_mandar_texto_cru(&mut self, t: String) -> Result<(), ()>;
}

impl Cru for Cliente {
    async fn ws_mandar_ping(&mut self) -> Result<(), ()> {
        use futures_util::SinkExt;
        let t = serde_json::to_string(&DoCliente::Ping).unwrap();
        self.ws
            .send(tokio_tungstenite::tungstenite::Message::Text(t.into()))
            .await
            .map_err(|_| ())
    }

    async fn ws_mandar_texto_cru(&mut self, t: String) -> Result<(), ()> {
        use futures_util::SinkExt;
        self.ws
            .send(tokio_tungstenite::tungstenite::Message::Text(t.into()))
            .await
            .map_err(|_| ())
    }
}
