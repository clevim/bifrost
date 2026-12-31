//! Bifröst: transmita a tela, o som dos programas e a câmera, e assista quem está no ar.
//!
//! Sem sidebar fixa: o palco é o espaço inteiro com partículas na GPU e o grafo vivo.
//! Clicar no seu nó abre o menu radial; cada tela ou câmera gera um satélite ligado ao nó;
//! assistir liga os nós por partículas; e qualquer transmissão ou câmera pode ser solta
//! (detach) numa janela própria.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod config;
mod convite;
mod enfeites;
mod grafo;
mod icones;
mod logo;
mod motor;
mod movimento;
mod particulas;
mod sala;
mod sistema;
mod tema;
mod ui;
mod video;

use std::sync::Arc;
use std::time::{Duration, Instant};

use iced::keyboard;
use iced::window;
use iced::{Element, Size, Subscription, Task};

use config::{Config, Conteudo, Qualidade, UltimaSala};
use convite::PapelConvite;
use motor::{
    Comando, Destino, Evento, EventoTile, EventoTransmissao, Fonte, Motor, PedidoTransmissao,
    SalaNova,
};
use sala::{AlvoTile, Conexao, EstadoEu, EstadoTile, JanelaSolta, Pessoa, Sala, Tile, Transmissao};

/// Instrument Sans (OFL, google/fonts), instâncias estáticas 400/500/600/700 tiradas da
/// fonte variável oficial: o cosmic-text não aplica o eixo `wght` na medida das letras.
const FONTES: [&[u8]; 4] = [
    include_bytes!("../../../assets/fontes/InstrumentSans-Regular.ttf"),
    include_bytes!("../../../assets/fontes/InstrumentSans-Medium.ttf"),
    include_bytes!("../../../assets/fontes/InstrumentSans-SemiBold.ttf"),
    include_bytes!("../../../assets/fontes/InstrumentSans-Bold.ttf"),
];
const ICONE_PNG: &[u8] = include_bytes!("../../../assets/favicon.png");

fn main() -> iced::Result {
    // Antes de qualquer thread e do GStreamer: mexe no ambiente do processo.
    sistema::preparar();
    env_logger::Builder::from_env(
        env_logger::Env::default()
            // iced_winit em info despeja os atributos da janela, com os bytes do ícone
            // (dezenas de milhares de linhas) a cada abertura
            .default_filter_or(
                "info,str0m=warn,wgpu=warn,wgpu_hal=error,naga=warn,iced_wgpu=warn,iced_winit=warn,\
                 zbus=warn,tracing=warn",
            ),
    )
    .init();
    sistema::instalar_atalho();
    iced::daemon(App::novo, App::update, App::view)
        .title(App::titulo)
        .theme(|_: &App, _| tema::tema())
        .subscription(App::subscription)
        .font(FONTES[0])
        .font(FONTES[1])
        .font(FONTES[2])
        .font(FONTES[3])
        .default_font(tema::FONTE)
        .antialiasing(true)
        .run()
}

fn icone_da_janela() -> Option<window::Icon> {
    let d = png::Decoder::new(std::io::Cursor::new(ICONE_PNG));
    let mut leitor = d.read_info().ok()?;
    let mut buf = vec![0; leitor.output_buffer_size()?];
    let info = leitor.next_frame(&mut buf).ok()?;
    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
        return None;
    }
    buf.truncate(info.buffer_size());
    window::icon::from_rgba(buf, info.width, info.height).ok()
}

/// Tela de entrada (no lugar dos `prompt()` da web).
#[derive(Debug, Default)]
pub struct Entrada {
    pub servidor: String,
    pub nome: String,
    pub colar: String,
    pub access_id: String,
    pub access_segredo: String,
    pub mostrar_access: bool,
    pub ocupado: bool,
    pub erro: Option<String>,
}

pub enum Tela {
    Entrada(Entrada),
    Sala(Box<Sala>),
}

pub struct App {
    pub cfg: Config,
    pub tela: Tela,
    pub agora: Instant,
    pub aberto: Instant,
    pub reduzir: bool,
    pub janela: window::Id,
    pub focada: bool,
    /// Fechando a janela principal: espera o motor parar antes de encerrar.
    pub fechando: bool,
    /// Janela principal minimizada (só o X11 e o Windows contam; no Wayland o compositor
    /// já para de mandar quadros para uma janela que não aparece).
    pub minimizada: bool,
    /// O sistema sabe dizer se a janela está minimizada? (No Wayland, não.)
    pub sabe_minimizada: bool,
    pub aviso: Option<(String, Instant)>,
    /// A abertura da logo começa no primeiro quadro desenhado (a GPU pode demorar a subir).
    pub desenhou: bool,
    /// Última vez que o mouse andou sobre uma tela cheia.
    pub mexeu: Instant,
}

#[derive(Debug, Clone)]
pub enum Message {
    Quadro(Instant),
    Janela(window::Id, window::Event),
    JanelaAberta(window::Id),
    ConferirMinimizada,
    Minimizada(Option<bool>),
    MenosMovimento(bool),
    Esc,
    FecharAviso,
    // entrada
    Servidor(String),
    Nome(String),
    Colar(String),
    AccessId(String),
    AccessSegredo(String),
    MostrarAccess,
    Entrar,
    CriarSala,
    UltimaSala,
    SalaCriada(Result<SalaNova, String>),
    ConviteGerado(Box<convite::Convite>, Result<String, String>),
    // sala
    Motor(Evento),
    MotorParou,
    /// O limite de espera para fechar o app passou.
    FecharJa,
    Compartilhar(Fonte),
    PararCompartilhar(Fonte),
    AlternarCompartilhar(Fonte),
    Telas(Result<Vec<motor::OpcaoTela>, String>),
    Miniatura(motor::AlvoTela, Option<iced::widget::image::Handle>),
    EscolherTela(motor::AlvoTela),
    FecharTelas,
    /// Ver ou esconder o seu tile (sua tela / sua câmera).
    VerPropria(Fonte, bool),
    AlternarPropria(Fonte),
    Silenciar,
    AlternarAjustes,
    AlternarVerGrafo,
    AlternarTiraCameras,
    AbrirProgramas,
    Programas(Result<Vec<motor::ProgramaSom>, String>),
    AtualizarProgramas,
    AlternarPrograma(String),
    TodosProgramas,
    Conteudo(Conteudo),
    AbrirQualidades,
    Qualidade(Qualidade),
    Assistir(motor::PeerId),
    Fechar(motor::PeerId),
    Destacar(AlvoTile),
    TelaCheia(AlvoTile),
    /// O mouse andou sobre um tile em tela cheia (mostra os controles).
    MouseMexeu,
    /// Soltar (detach) uma live ou câmera em uma janela separada.
    Soltar(AlvoTile),
    /// Reacoplar a janela destacada de volta na janela principal.
    Acoplar(window::Id),
    /// Fixar janela destacada sempre no topo (PiP).
    FixarJanela(window::Id),
    /// Tela cheia de uma janela destacada.
    TelaCheiaJanela(window::Id),
    Volume(motor::PeerId, f32),
    Mudo(motor::PeerId),
    Solo(motor::PeerId),
    Convidar,
    LinkCopiado,
    TrocarSala,
    EditarNome,
    NomeEditado(String),
    SalvarNome,
    CancelarNome,
}

impl From<grafo::Acao> for Message {
    fn from(a: grafo::Acao) -> Self {
        match a {
            grafo::Acao::Assistir(e) => Message::Assistir(e),
            grafo::Acao::AlternarPropria(f) => Message::AlternarPropria(f),
            grafo::Acao::AlternarCompartilhar(f) => Message::AlternarCompartilhar(f),
            grafo::Acao::Silenciar => Message::Silenciar,
            grafo::Acao::Ajustes => Message::AlternarAjustes,
            grafo::Acao::Convidar => Message::Convidar,
        }
    }
}

impl App {
    fn novo() -> (Self, Task<Message>) {
        let cfg = Config::carregar();
        let agora = Instant::now();
        let entrada = Entrada {
            servidor: cfg.servidor.clone(),
            nome: cfg.nome.clone(),
            access_id: cfg.access.client_id.clone(),
            access_segredo: cfg.access.client_secret.clone(),
            ..Default::default()
        };
        let reduzir = cfg.reduzir_movimento;
        let (janela, abrir) = window::open(window::Settings {
            size: Size::new(1280.0, 800.0),
            min_size: Some(Size::new(760.0, 520.0)),
            icon: icone_da_janela(),
            // Deve corresponder ao StartupWMClass/ícone do arquivo .desktop para que
            // Wayland e X11 agrupem a janela com o ícone correto na barra de tarefas.
            #[cfg(target_os = "linux")]
            platform_specific: window::settings::PlatformSpecific {
                application_id: "bifrost".into(),
                ..Default::default()
            },
            // Sem isto o iced fecha a janela sozinho e o CloseRequested nunca chega:
            // o app saía sem se despedir do servidor (que registrava a queda).
            exit_on_close_request: false,
            ..Default::default()
        });
        let app = App {
            cfg,
            tela: Tela::Entrada(entrada),
            agora,
            aberto: agora,
            reduzir,
            janela,
            focada: true,
            fechando: false,
            minimizada: false,
            sabe_minimizada: true,
            aviso: None,
            desenhou: false,
            mexeu: agora,
        };
        let sistema = Task::perform(
            async {
                tokio::task::spawn_blocking(movimento::sistema_pede_menos_movimento)
                    .await
                    .unwrap_or(false)
            },
            Message::MenosMovimento,
        );
        (
            app,
            Task::batch([abrir.map(Message::JanelaAberta), sistema]),
        )
    }

    fn titulo(&self, id: window::Id) -> String {
        if id == self.janela {
            return match &self.tela {
                Tela::Sala(s) if s.eu.no_ar() => "Bifröst · no ar".into(),
                Tela::Sala(_) => "Bifröst · na sala".into(),
                Tela::Entrada(_) => "Bifröst".into(),
            };
        }
        if let Tela::Sala(s) = &self.tela {
            if let Some(j) = s.soltas.get(&id) {
                return match j.alvo {
                    AlvoTile::Propria(Fonte::Tela) => "Bifröst · Sua tela".into(),
                    AlvoTile::Propria(Fonte::Camera) => "Bifröst · Sua câmera".into(),
                    AlvoTile::Remoto(emissor) => {
                        let nome = s
                            .no_ar
                            .get(&emissor)
                            .map(|t| t.nome.as_str())
                            .unwrap_or("Transmissão");
                        if s.eh_camera(emissor) {
                            format!("Bifröst · {nome} (câmera)")
                        } else {
                            format!("Bifröst · {nome}")
                        }
                    }
                };
            }
        }
        "Bifröst".into()
    }

    fn salvar_cfg(&self) {
        if let Err(e) = self.cfg.salvar() {
            log::warn!("config: não deu para salvar: {e}");
        }
    }

    fn avisar(&mut self, texto: impl Into<String>) {
        self.aviso = Some((texto.into(), self.agora));
    }

    /// Alguma animação de interface (não as de GPU) andando agora?
    fn animando(&self) -> bool {
        if self.reduzir || self.minimizada {
            return false;
        }
        let t = self.agora;
        let recente = |i: Instant, s: f32| movimento::decorrido(i, t) < s;
        if recente(self.aberto, logo::DURACAO_ABERTURA + 0.1) {
            return true;
        }
        match &self.tela {
            Tela::Entrada(_) => false,
            Tela::Sala(s) => {
                s.ar_mudou.is_some_and(|i| recente(i, 0.9))
                    || s.pessoas.values().any(|p| recente(p.chegou, 0.5))
                    || s.no_ar.values().any(|t| recente(t.desde, 0.5))
                    || s.link_copiado.is_some_and(|i| recente(i, 0.4))
            }
        }
    }

    fn subscription(&self) -> Subscription<Message> {
        let mut subs = vec![
            window::events().map(|(id, e)| Message::Janela(id, e)),
            keyboard::listen().filter_map(|e| match e {
                keyboard::Event::KeyPressed {
                    key: keyboard::Key::Named(keyboard::key::Named::Escape),
                    ..
                } => Some(Message::Esc),
                _ => None,
            }),
        ];
        if self.animando() {
            subs.push(window::frames().map(Message::Quadro));
        }
        if !self.focada && self.sabe_minimizada {
            subs.push(
                iced::time::every(Duration::from_secs(1)).map(|_| Message::ConferirMinimizada),
            );
        }
        if let Tela::Sala(s) = &self.tela {
            if s.ajustes_abertos && s.programas_abertos {
                subs.push(
                    iced::time::every(Duration::from_secs(4)).map(|_| Message::AtualizarProgramas),
                );
            }
        }
        if self.aviso.is_some() {
            subs.push(iced::time::every(Duration::from_millis(500)).map(Message::Quadro));
        }
        if let Tela::Sala(s) = &self.tela {
            if s.link_copiado
                .is_some_and(|i| movimento::decorrido(i, self.agora) < 2.0)
            {
                subs.push(iced::time::every(Duration::from_millis(250)).map(Message::Quadro));
            }
        }
        if let Tela::Sala(s) = &self.tela {
            // tela cheia: relê o relógio para esconder os controles com o mouse parado
            let cheia = s.cheia.is_some() || s.soltas.values().any(|j| j.cheia);
            if cheia && movimento::decorrido(self.mexeu, self.agora) < 3.0 {
                subs.push(iced::time::every(Duration::from_millis(500)).map(Message::Quadro));
            }
        }
        Subscription::batch(subs)
    }

    fn update(&mut self, m: Message) -> Task<Message> {
        let t = self.atualizar(m);
        if let Tela::Sala(s) = &mut self.tela {
            let titulo = ui::titulo_do_palco(s);
            if s.mensagem.0 != titulo {
                s.mensagem = (titulo, self.agora);
            }
        }
        self.sincronizar_segundo_plano();
        t
    }

    /// Pausa a prévia local na pipeline e os eventos de VU quando nada na tela os mostra
    /// (janela minimizada, em segundo plano sem painel de ajustes, modo grafo ou tela cheia).
    fn sincronizar_segundo_plano(&self) {
        let Tela::Sala(s) = &self.tela else {
            return;
        };
        let mostrar_grafo = s.ver_grafo || !s.tem_tiles_no_palco();
        for fonte in [Fonte::Tela, Fonte::Camera] {
            let alvo = AlvoTile::Propria(fonte);
            let visivel_em_solta = s
                .soltas
                .values()
                .any(|j| j.alvo == alvo && !j.minimizada);
            let visivel_na_principal = !self.minimizada
                && !s.esta_solto(alvo)
                && !mostrar_grafo
                && (s.cheia.is_none() || s.cheia == Some(alvo));
            s.motor
                .pausar_propria(fonte, !(visivel_em_solta || visivel_na_principal));
        }
        let vu_visivel = !self.minimizada
            && s.cheia.is_none()
            && (s.ajustes_abertos || (self.focada && mostrar_grafo));
        s.motor.definir_vu_visivel(vu_visivel);
    }

    fn atualizar(&mut self, m: Message) -> Task<Message> {
        self.agora = Instant::now();
        if self
            .aviso
            .as_ref()
            .is_some_and(|(_, t)| self.agora.saturating_duration_since(*t) > Duration::from_secs(8))
        {
            self.aviso = None;
        }
        match m {
            Message::Quadro(_) => {
                if !self.desenhou {
                    self.desenhou = true;
                    self.aberto = self.agora;
                }
                Task::none()
            }
            Message::MouseMexeu => {
                self.mexeu = self.agora;
                Task::none()
            }
            Message::JanelaAberta(id) => sistema::icone_da_barra(id),
            Message::Janela(id, e) => {
                if id != self.janela {
                    // Janela destacada (pop-out): fechar no X reacopla na janela principal
                    // sem encerrar a transmissão; minimizada, pausa redesenho e prévia.
                    match e {
                        window::Event::CloseRequested => return self.acoplar_janela(id),
                        window::Event::Focused => {
                            if let Tela::Sala(s) = &mut self.tela {
                                if let Some(j) = s.soltas.get_mut(&id) {
                                    j.minimizada = false;
                                }
                            }
                        }
                        window::Event::Resized(t) => {
                            if let Tela::Sala(s) = &mut self.tela {
                                if let Some(j) = s.soltas.get_mut(&id) {
                                    j.minimizada = t.width < 1.0 || t.height < 1.0;
                                }
                            }
                        }
                        _ => {}
                    }
                    return Task::none();
                }
                match e {
                    window::Event::Focused => {
                        self.focada = true;
                        self.minimizada = false;
                    }
                    window::Event::Unfocused => {
                        self.focada = false;
                        return window::is_minimized(id).map(Message::Minimizada);
                    }
                    window::Event::Resized(t) => {
                        self.minimizada = t.width < 1.0 || t.height < 1.0;
                    }
                    window::Event::CloseRequested => return self.fechar_tudo(),
                    _ => {}
                }
                Task::none()
            }
            Message::ConferirMinimizada => window::is_minimized(self.janela).map(Message::Minimizada),
            Message::Minimizada(m) => {
                match m {
                    Some(m) => self.minimizada = m,
                    None => self.sabe_minimizada = false,
                }
                Task::none()
            }
            Message::MenosMovimento(s) => {
                self.reduzir = self.cfg.reduzir_movimento || s;
                Task::none()
            }
            Message::FecharAviso => {
                self.aviso = None;
                Task::none()
            }
            Message::Esc => {
                if let Tela::Sala(s) = &mut self.tela {
                    if s.telas.take().is_some() {
                        return Task::none();
                    }
                    if s.cheia.take().is_some() {
                        return window::set_mode(self.janela, window::Mode::Windowed);
                    }
                    // Se alguma janela solta estiver em tela cheia, sai dela.
                    let soltas_cheias: Vec<window::Id> = s
                        .soltas
                        .iter_mut()
                        .filter_map(|(wid, j)| {
                            if j.cheia {
                                j.cheia = false;
                                Some(*wid)
                            } else {
                                None
                            }
                        })
                        .collect();
                    if !soltas_cheias.is_empty() {
                        return Task::batch(
                            soltas_cheias
                                .into_iter()
                                .map(|wid| window::set_mode(wid, window::Mode::Windowed)),
                        );
                    }
                    if s.editando_nome.take().is_some() {
                        return Task::none();
                    }
                    if s.ajustes_abertos {
                        s.ajustes_abertos = false;
                        s.programas_abertos = false;
                        s.qualidades_abertas = false;
                        return Task::none();
                    }
                }
                self.aviso = None;
                Task::none()
            }
            Message::Servidor(v) => self.na_entrada(|e| e.servidor = v),
            Message::Nome(v) => self.na_entrada(|e| e.nome = v),
            Message::Colar(v) => self.na_entrada(|e| e.colar = v),
            Message::AccessId(v) => self.na_entrada(|e| e.access_id = v),
            Message::AccessSegredo(v) => self.na_entrada(|e| e.access_segredo = v),
            Message::MostrarAccess => self.na_entrada(|e| e.mostrar_access = !e.mostrar_access),
            Message::Entrar => self.entrar_colado(),
            Message::CriarSala => self.criar_sala(),
            Message::UltimaSala => self.entrar_ultima(),
            Message::SalaCriada(r) => match r {
                Ok(s) => {
                    let ultima = UltimaSala {
                        sala: s.sala,
                        convite_espectador: s.convite_espectador,
                        convite_emissor: Some(s.convite_emissor),
                        expira: Some(s.expira),
                    };
                    self.entrar_em(ultima, None)
                }
                Err(e) => self.na_entrada(|en| {
                    en.ocupado = false;
                    en.erro = Some(e);
                }),
            },
            Message::ConviteGerado(c, r) => match r {
                Ok(espectador) => {
                    let ultima = UltimaSala {
                        sala: c.sala.clone(),
                        convite_espectador: espectador,
                        convite_emissor: Some(c.convite.clone()),
                        expira: c.expira,
                    };
                    self.entrar_em(ultima, c.base.clone())
                }
                Err(e) => self.na_entrada(|en| {
                    en.ocupado = false;
                    en.erro = Some(format!(
                        "Este é um convite de emissor; para entrar na sala também é preciso o link de quem assiste. ({e})"
                    ));
                }),
            },
            Message::Motor(e) => self.evento(e),
            Message::MotorParou => {
                if self.fechando {
                    iced::exit()
                } else {
                    Task::none()
                }
            }
            Message::FecharJa => iced::exit(),
            Message::TrocarSala => {
                let mut fechar_soltas = Vec::new();
                if let Tela::Sala(s) = &mut self.tela {
                    s.motor.enviar(Comando::Sair);
                    for (wid, _) in s.soltas.drain() {
                        fechar_soltas.push(window::close(wid));
                    }
                }
                let mut en = self.entrada_padrao();
                en.colar.clear();
                self.tela = Tela::Entrada(en);
                self.aberto = self.agora;
                fechar_soltas.push(window::set_mode(self.janela, window::Mode::Windowed));
                Task::batch(fechar_soltas)
            }
            outra => self.na_sala(outra),
        }
    }

    fn acoplar_janela(&mut self, id: window::Id) -> Task<Message> {
        if let Tela::Sala(s) = &mut self.tela {
            if s.soltas.remove(&id).is_some() {
                return window::close(id);
            }
        }
        window::close(id)
    }

    fn entrada_padrao(&self) -> Entrada {
        Entrada {
            servidor: self.cfg.servidor.clone(),
            nome: self.cfg.nome.clone(),
            access_id: self.cfg.access.client_id.clone(),
            access_segredo: self.cfg.access.client_secret.clone(),
            ..Default::default()
        }
    }

    fn na_entrada(&mut self, f: impl FnOnce(&mut Entrada)) -> Task<Message> {
        if let Tela::Entrada(e) = &mut self.tela {
            f(e);
        }
        Task::none()
    }

    /// Fecha tudo só depois que o motor parou as transmissões e saiu da sala.
    fn fechar_tudo(&mut self) -> Task<Message> {
        let Tela::Sala(s) = &mut self.tela else {
            return iced::exit();
        };
        if self.fechando {
            return Task::none();
        }
        self.fechando = true;
        s.motor.enviar(Comando::Sair);
        let mut tarefas: Vec<Task<Message>> = s
            .soltas
            .drain()
            .map(|(wid, _)| window::close(wid))
            .collect();
        tarefas.push(Task::perform(
            tokio::time::sleep(Duration::from_secs(7)),
            |_| Message::FecharJa,
        ));
        Task::batch(tarefas)
    }

    /// Valida o formulário e guarda servidor, nome e Access.
    fn ler_entrada(&mut self) -> Result<(), String> {
        let Tela::Entrada(e) = &mut self.tela else {
            return Err(String::new());
        };
        let servidor = e.servidor.trim().trim_end_matches('/').to_string();
        if !(servidor.starts_with("https://") || servidor.starts_with("http://")) {
            return Err("O servidor precisa começar com https:// (ou http:// para testes).".into());
        }
        let nome = e.nome.trim().to_string();
        if nome.is_empty() {
            return Err("Escreva seu nome: é como os outros vão ver você.".into());
        }
        if nome.chars().count() > 40 {
            return Err("O nome pode ter até 40 letras.".into());
        }
        self.cfg.servidor = servidor;
        self.cfg.nome = nome;
        self.cfg.access.client_id = e.access_id.trim().to_string();
        self.cfg.access.client_secret = e.access_segredo.trim().to_string();
        Ok(())
    }

    fn falha_entrada(&mut self, erro: String) -> Task<Message> {
        self.na_entrada(|e| {
            e.ocupado = false;
            e.erro = Some(erro);
        })
    }

    fn entrar_colado(&mut self) -> Task<Message> {
        if let Err(e) = motor::RECURSOS.sala {
            return self.falha_entrada(e.into());
        }
        if let Err(e) = self.ler_entrada() {
            return self.falha_entrada(e);
        }
        let colado = match &self.tela {
            Tela::Entrada(e) => e.colar.clone(),
            Tela::Sala(_) => return Task::none(),
        };
        let c = match convite::entender(&colado) {
            Ok(c) => c,
            Err(e) => return self.falha_entrada(e.to_string()),
        };
        if let Some(b) = &c.base {
            self.cfg.servidor = b.clone();
        }
        match c.papel {
            PapelConvite::Espectador => {
                let ultima = UltimaSala {
                    sala: c.sala.clone(),
                    convite_espectador: c.convite.clone(),
                    convite_emissor: None,
                    expira: c.expira,
                };
                self.entrar_em(ultima, c.base)
            }
            PapelConvite::Emissor => {
                let _ = self.na_entrada(|e| {
                    e.ocupado = true;
                    e.erro = None;
                });
                let (srv, cab, sala) = (
                    self.cfg.servidor.clone(),
                    self.cfg.access.cabecalhos(),
                    c.sala.clone(),
                );
                let c = Box::new(c);
                Task::perform(motor::gerar_convite_espectador(srv, cab, sala), move |r| {
                    Message::ConviteGerado(c.clone(), r)
                })
            }
        }
    }

    fn criar_sala(&mut self) -> Task<Message> {
        if let Err(e) = motor::RECURSOS.sala {
            return self.falha_entrada(e.into());
        }
        if let Err(e) = self.ler_entrada() {
            return self.falha_entrada(e);
        }
        let _ = self.na_entrada(|e| {
            e.ocupado = true;
            e.erro = None;
        });
        Task::perform(
            motor::criar_sala(self.cfg.servidor.clone(), self.cfg.access.cabecalhos()),
            Message::SalaCriada,
        )
    }

    fn entrar_ultima(&mut self) -> Task<Message> {
        if let Err(e) = motor::RECURSOS.sala {
            return self.falha_entrada(e.into());
        }
        if let Err(e) = self.ler_entrada() {
            return self.falha_entrada(e);
        }
        match self.cfg.ultima_sala.clone() {
            Some(u) => self.entrar_em(u, None),
            None => Task::none(),
        }
    }

    fn entrar_em(&mut self, u: UltimaSala, base: Option<String>) -> Task<Message> {
        if let Some(b) = base {
            self.cfg.servidor = b;
        }
        let destino = Destino {
            servidor: self.cfg.servidor.clone(),
            cabecalhos: self.cfg.access.cabecalhos(),
            sala: u.sala.clone(),
            convite_espectador: u.convite_espectador.clone(),
            convite_emissor: u.convite_emissor.clone(),
            nome: self.cfg.nome.clone(),
        };
        self.cfg.ultima_sala = Some(u);
        self.salvar_cfg();
        let (motor, eventos) = Motor::iniciar(destino.clone());
        let (tarefa, handle) = Task::run(eventos.into_stream(), Message::Motor)
            .chain(Task::done(Message::MotorParou))
            .abortable();
        let mut sala = Sala::novo(destino, motor, handle.abort_on_drop(), self.agora);
        sala.eu.som = motor::descrever_som(&self.cfg.transmissao.programas);
        self.tela = Tela::Sala(Box::new(sala));
        self.aberto = self.agora;
        let programas = Task::perform(motor::listar_programas(), Message::Programas);
        Task::batch([tarefa, programas])
    }

    fn evento(&mut self, e: Evento) -> Task<Message> {
        let agora = self.agora;
        let Tela::Sala(s) = &mut self.tela else {
            return Task::none();
        };
        match e {
            Evento::Conectando { tentativa } => {
                if s.con != Conexao::NaSala || tentativa > 1 {
                    s.con = Conexao::Conectando(tentativa);
                }
            }
            Evento::NaSala { voce } => {
                s.con = Conexao::NaSala;
                if s.voce != Some(voce) {
                    s.pessoas.clear();
                    s.no_ar.retain(|e, _| s.eu.eh_meu_emissor(*e));
                }
                s.voce = Some(voce);
                s.pessoas.insert(
                    voce,
                    Pessoa {
                        nome: s.destino.nome.clone(),
                        papel: motor::Papel::Espectador,
                        chegou: agora,
                    },
                );
            }
            Evento::Recusado(m) => {
                s.con = Conexao::Recusado(traduzir_recusa(&m));
            }
            Evento::Caiu(m) => {
                s.con = Conexao::Caiu(m);
            }
            Evento::Encerrado => {}
            Evento::Entrou { quem, nome, papel } => {
                if !s.eu.eh_meu_emissor(quem) {
                    s.pessoas.insert(
                        quem,
                        Pessoa {
                            nome,
                            papel,
                            chegou: agora,
                        },
                    );
                }
            }
            Evento::Saiu { quem } => {
                s.pessoas.remove(&quem);
            }
            Evento::NoAr {
                emissor,
                nome,
                camera,
            } if !s.eu.eh_meu_emissor(emissor) => {
                s.no_ar.entry(emissor).or_insert(Transmissao {
                    nome,
                    desde: agora,
                    altura: None,
                    camera,
                });
            }
            Evento::ForaDoAr { emissor } => {
                let alvo = AlvoTile::Remoto(emissor);
                s.no_ar.remove(&emissor);
                s.tiles.retain(|t| t.emissor != emissor);
                if s.destaque == Some(alvo) {
                    s.destaque = None;
                }
                let mut tarefas = Vec::new();
                if let Some(wid) = s.janela_de(alvo) {
                    s.soltas.remove(&wid);
                    tarefas.push(window::close(wid));
                }
                if s.cheia == Some(alvo) {
                    s.cheia = None;
                    tarefas.push(window::set_mode(self.janela, window::Mode::Windowed));
                }
                if !tarefas.is_empty() {
                    return Task::batch(tarefas);
                }
            }
            Evento::NoAr { .. } => {}
            Evento::VuEu(n) => {
                s.eu.vu = if n > s.eu.vu {
                    n
                } else {
                    s.eu.vu * 0.75 + n * 0.25
                };
            }
            Evento::Aviso(m) => {
                self.avisar(m);
            }
            Evento::Tile { emissor, ev } => {
                if let Some(t) = s.tiles.iter_mut().find(|t| t.emissor == emissor) {
                    match ev {
                        EventoTile::Conectado => t.estado = EstadoTile::Conectado,
                        EventoTile::Desconectado => t.estado = EstadoTile::SemSinal,
                        EventoTile::PrimeiroQuadro => t.estado = EstadoTile::Recebendo,
                        EventoTile::Estatistica {
                            fps,
                            kbps,
                            rtt_ms,
                            resolucao,
                        } => {
                            t.fps = fps;
                            t.kbps = kbps;
                            t.rtt_ms = rtt_ms;
                            if resolucao.0 > 0 {
                                t.resolucao = Some(resolucao);
                                if let Some(tr) = s.no_ar.get_mut(&emissor) {
                                    tr.altura = Some(resolucao.1);
                                }
                            }
                        }
                        EventoTile::Nivel(n) => {
                            t.com_som = true;
                            t.nivel = if n > t.nivel {
                                n
                            } else {
                                t.nivel * 0.75 + n * 0.25
                            };
                        }
                        EventoTile::Erro(m) => t.estado = EstadoTile::Erro(m),
                    }
                }
            }
            Evento::Transmissao(fonte, t) => return self.transmissao(fonte, t),
        }
        Task::none()
    }

    fn transmissao(&mut self, fonte: Fonte, t: EventoTransmissao) -> Task<Message> {
        let agora = self.agora;
        let Tela::Sala(s) = &mut self.tela else {
            return Task::none();
        };
        let antes_no_ar = s.eu.no_ar();
        match t {
            EventoTransmissao::Escolhendo(texto) => {
                s.eu.canal_mut(fonte).estado = EstadoEu::Abrindo(texto);
            }
            EventoTransmissao::Iniciando => {
                s.eu.canal_mut(fonte).estado = EstadoEu::Abrindo("Preparando a transmissão…");
            }
            EventoTransmissao::NoAr { resolucao, som, .. } => {
                let canal = s.eu.canal_mut(fonte);
                canal.estado = EstadoEu::NoAr;
                canal.erro = None;
                canal.desde = Some(agora);
                canal.medidas = motor::Medidas {
                    resolucao,
                    ..Default::default()
                };
                if fonte == Fonte::Tela {
                    s.eu.som = som;
                }
                if !antes_no_ar {
                    s.ar_mudou = Some(agora);
                }
            }
            EventoTransmissao::MeuEmissor(id) => {
                s.eu.canal_mut(fonte).meu_emissor = Some(id);
                s.no_ar.remove(&id);
                s.pessoas.remove(&id);
            }
            EventoTransmissao::Medidas(m) => {
                s.eu.canal_mut(fonte).medidas = m;
            }
            EventoTransmissao::Som(som) => {
                if fonte == Fonte::Tela {
                    s.eu.som = som;
                }
            }
            EventoTransmissao::Erro(e) => {
                s.eu.canal_mut(fonte).erro = Some(e.clone());
                self.avisar(e);
            }
            EventoTransmissao::Parou => {
                let canal = s.eu.canal_mut(fonte);
                canal.estado = EstadoEu::Fora;
                canal.medidas = motor::Medidas::default();
                canal.desde = None;
                if let Some(id) = canal.meu_emissor.take() {
                    s.no_ar.remove(&id);
                    s.pessoas.remove(&id);
                }
                if fonte == Fonte::Tela {
                    s.eu.vu = 0.0;
                }
                let alvo = AlvoTile::Propria(fonte);
                if s.destaque == Some(alvo) {
                    s.destaque = None;
                }
                if antes_no_ar && !s.eu.no_ar() {
                    s.ar_mudou = Some(agora);
                }
                let mut tarefas = Vec::new();
                if let Some(wid) = s.janela_de(alvo) {
                    s.soltas.remove(&wid);
                    tarefas.push(window::close(wid));
                }
                if s.cheia == Some(alvo) {
                    s.cheia = None;
                    tarefas.push(window::set_mode(self.janela, window::Mode::Windowed));
                }
                if !tarefas.is_empty() {
                    return Task::batch(tarefas);
                }
            }
        }
        Task::none()
    }

    fn na_sala(&mut self, m: Message) -> Task<Message> {
        let agora = self.agora;
        let janela_principal = self.janela;
        let cfg_tx = &mut self.cfg.transmissao;
        let Tela::Sala(s) = &mut self.tela else {
            return Task::none();
        };
        let mut salvar = false;
        let tarefa = match m {
            Message::AlternarCompartilhar(fonte) => {
                if s.eu.canal(fonte).ativo() {
                    s.eu.canal_mut(fonte).estado = EstadoEu::Parando;
                    s.motor.enviar(Comando::PararTransmissao(fonte));
                    Task::none()
                } else {
                    self.iniciar_fonte(fonte)
                }
            }
            Message::Compartilhar(fonte) => self.iniciar_fonte(fonte),
            // Sem lista (fora do KDE, no Linux): quem pergunta é o portal do sistema.
            Message::Telas(Ok(v)) if v.is_empty() => {
                self.transmitir(Fonte::Tela, None);
                Task::none()
            }
            Message::Telas(Ok(v)) => {
                let fotos = Task::batch(v.iter().map(|o| {
                    let alvo = o.alvo.clone();
                    Task::perform(motor::miniatura(alvo.clone()), move |m| {
                        Message::Miniatura(alvo.clone(), m)
                    })
                }));
                s.telas = Some(v);
                fotos
            }
            Message::Telas(Err(e)) => {
                self.avisar(&e);
                Task::none()
            }
            Message::Miniatura(alvo, m) => {
                if let Some(o) = s.telas.iter_mut().flatten().find(|o| o.alvo == alvo) {
                    o.miniatura = m;
                }
                Task::none()
            }
            Message::EscolherTela(alvo) => {
                s.telas = None;
                self.transmitir(Fonte::Tela, Some(alvo));
                Task::none()
            }
            Message::FecharTelas => {
                s.telas = None;
                Task::none()
            }
            Message::PararCompartilhar(fonte) => {
                if s.eu.canal(fonte).ativo() {
                    s.eu.canal_mut(fonte).estado = EstadoEu::Parando;
                    s.motor.enviar(Comando::PararTransmissao(fonte));
                }
                Task::none()
            }
            Message::VerPropria(fonte, ver) => {
                s.motor.mostrar_propria(fonte, ver);
                if ver {
                    s.ver_grafo = false;
                } else {
                    let alvo = AlvoTile::Propria(fonte);
                    if s.destaque == Some(alvo) {
                        s.destaque = None;
                    }
                    if let Some(wid) = s.janela_de(alvo) {
                        s.soltas.remove(&wid);
                        return window::close(wid);
                    }
                }
                Task::none()
            }
            Message::AlternarPropria(fonte) => {
                let vendo = s.motor.vista_propria(fonte).is_some();
                if vendo && s.ver_grafo {
                    // Já está ligada, só estávamos olhando o grafo: volta para o vídeo
                    s.ver_grafo = false;
                    Task::none()
                } else {
                    s.motor.mostrar_propria(fonte, !vendo);
                    if !vendo {
                        s.ver_grafo = false;
                        Task::none()
                    } else {
                        let alvo = AlvoTile::Propria(fonte);
                        if s.destaque == Some(alvo) {
                            s.destaque = None;
                        }
                        if let Some(wid) = s.janela_de(alvo) {
                            s.soltas.remove(&wid);
                            window::close(wid)
                        } else {
                            Task::none()
                        }
                    }
                }
            }
            Message::Silenciar => {
                cfg_tx.silenciado = !cfg_tx.silenciado;
                s.motor.enviar(Comando::Silenciar(cfg_tx.silenciado));
                salvar = true;
                Task::none()
            }
            Message::AlternarAjustes => {
                s.ajustes_abertos = !s.ajustes_abertos;
                if s.ajustes_abertos && s.programas.is_none() {
                    Task::perform(motor::listar_programas(), Message::Programas)
                } else {
                    Task::none()
                }
            }
            Message::AlternarVerGrafo => {
                s.ver_grafo = !s.ver_grafo;
                Task::none()
            }
            Message::AlternarTiraCameras => {
                s.tira_cameras_aberta = !s.tira_cameras_aberta;
                Task::none()
            }
            Message::AbrirProgramas => {
                s.programas_abertos = !s.programas_abertos;
                if s.programas_abertos {
                    Task::perform(motor::listar_programas(), Message::Programas)
                } else {
                    Task::none()
                }
            }
            Message::AtualizarProgramas => {
                Task::perform(motor::listar_programas(), Message::Programas)
            }
            Message::Programas(r) => {
                s.programas = Some(r);
                Task::none()
            }
            Message::AlternarPrograma(chave) => {
                if let Some(i) = cfg_tx.programas.iter().position(|p| *p == chave) {
                    cfg_tx.programas.remove(i);
                } else {
                    cfg_tx.programas.push(chave);
                }
                s.motor.enviar(Comando::Programas(cfg_tx.programas.clone()));
                if !s.eu.tela.no_ar() {
                    s.eu.som = motor::descrever_som(&cfg_tx.programas);
                }
                salvar = true;
                Task::none()
            }
            Message::TodosProgramas => {
                cfg_tx.programas.clear();
                s.motor.enviar(Comando::Programas(Vec::new()));
                if !s.eu.tela.no_ar() {
                    s.eu.som = motor::descrever_som(&cfg_tx.programas);
                }
                salvar = true;
                Task::none()
            }
            Message::Conteudo(c) => {
                cfg_tx.conteudo = c;
                s.motor.enviar(Comando::Conteudo(c));
                salvar = true;
                Task::none()
            }
            Message::AbrirQualidades => {
                s.qualidades_abertas = !s.qualidades_abertas;
                Task::none()
            }
            Message::Qualidade(q) => {
                cfg_tx.qualidade = q;
                s.qualidades_abertas = false;
                s.motor.enviar(Comando::Qualidade(q));
                salvar = true;
                Task::none()
            }
            Message::Assistir(emissor) => {
                if s.eu.eh_meu_emissor(emissor) || !s.no_ar.contains_key(&emissor) {
                    return Task::none();
                }
                let alvo = AlvoTile::Remoto(emissor);
                if let Some(wid) = s.janela_de(alvo) {
                    return window::gain_focus(wid);
                }
                s.ver_grafo = false;
                if s.assistindo(emissor) {
                    s.destaque = Some(alvo);
                } else {
                    let painel = video::Painel::novo();
                    s.tiles.push(Tile {
                        emissor,
                        painel: Arc::clone(&painel),
                        criado: agora,
                        estado: EstadoTile::Conectando,
                        fps: 0.0,
                        kbps: 0,
                        rtt_ms: None,
                        resolucao: None,
                        volume: 1.0,
                        mudo: false,
                        nivel: 0.0,
                        com_som: false,
                    });
                    s.motor.enviar(Comando::Assistir { emissor, painel });
                }
                Task::none()
            }
            Message::Fechar(emissor) => {
                let alvo = AlvoTile::Remoto(emissor);
                s.tiles.retain(|t| t.emissor != emissor);
                s.motor.enviar(Comando::PararDeAssistir(emissor));
                if s.destaque == Some(alvo) {
                    s.destaque = None;
                }
                let mut tarefas = Vec::new();
                if let Some(wid) = s.janela_de(alvo) {
                    s.soltas.remove(&wid);
                    tarefas.push(window::close(wid));
                }
                if s.cheia == Some(alvo) {
                    s.cheia = None;
                    tarefas.push(window::set_mode(janela_principal, window::Mode::Windowed));
                }
                Task::batch(tarefas)
            }
            Message::Destacar(alvo) => {
                s.destaque = if s.destaque == Some(alvo) {
                    None
                } else {
                    Some(alvo)
                };
                Task::none()
            }
            Message::TelaCheia(alvo) => {
                let (modo, nova) = if s.cheia == Some(alvo) {
                    (window::Mode::Windowed, None)
                } else {
                    (window::Mode::Fullscreen, Some(alvo))
                };
                s.cheia = nova;
                self.mexeu = self.agora;
                window::set_mode(janela_principal, modo)
            }
            Message::Soltar(alvo) => {
                if let Some(wid) = s.janela_de(alvo) {
                    return window::gain_focus(wid);
                }
                let eh_cam = match alvo {
                    AlvoTile::Propria(Fonte::Camera) => true,
                    AlvoTile::Propria(Fonte::Tela) => false,
                    AlvoTile::Remoto(e) => s.eh_camera(e),
                };
                let size = if eh_cam {
                    Size::new(480.0, 360.0)
                } else {
                    Size::new(960.0, 540.0)
                };
                let (wid, abrir) = window::open(window::Settings {
                    size,
                    min_size: Some(Size::new(300.0, 180.0)),
                    icon: icone_da_janela(),
                    #[cfg(target_os = "linux")]
                    platform_specific: window::settings::PlatformSpecific {
                        application_id: "bifrost".into(),
                        ..Default::default()
                    },
                    exit_on_close_request: false,
                    ..Default::default()
                });
                s.soltas.insert(
                    wid,
                    JanelaSolta {
                        alvo,
                        fixa: false,
                        cheia: false,
                        minimizada: false,
                    },
                );
                if s.destaque == Some(alvo) {
                    s.destaque = None;
                }
                let mut tarefas = vec![abrir.map(Message::JanelaAberta)];
                if s.cheia == Some(alvo) {
                    s.cheia = None;
                    tarefas.push(window::set_mode(janela_principal, window::Mode::Windowed));
                }
                Task::batch(tarefas)
            }
            Message::Acoplar(wid) => {
                s.soltas.remove(&wid);
                s.ver_grafo = false;
                window::close(wid)
            }
            Message::FixarJanela(wid) => {
                if let Some(j) = s.soltas.get_mut(&wid) {
                    j.fixa = !j.fixa;
                    let nivel = if j.fixa {
                        window::Level::AlwaysOnTop
                    } else {
                        window::Level::Normal
                    };
                    window::set_level(wid, nivel)
                } else {
                    Task::none()
                }
            }
            Message::TelaCheiaJanela(wid) => {
                if let Some(j) = s.soltas.get_mut(&wid) {
                    j.cheia = !j.cheia;
                    self.mexeu = self.agora;
                    let modo = if j.cheia {
                        window::Mode::Fullscreen
                    } else {
                        window::Mode::Windowed
                    };
                    window::set_mode(wid, modo)
                } else {
                    Task::none()
                }
            }
            Message::Volume(emissor, v) => {
                if let Some(t) = s.tiles.iter_mut().find(|t| t.emissor == emissor) {
                    t.volume = v;
                    if v > 0.0 && t.mudo {
                        t.mudo = false;
                        s.motor.enviar(Comando::Mudo(emissor, false));
                    }
                    s.motor.enviar(Comando::Volume(emissor, v));
                }
                Task::none()
            }
            Message::Mudo(emissor) => {
                if let Some(t) = s.tiles.iter_mut().find(|t| t.emissor == emissor) {
                    t.mudo = !t.mudo;
                    s.motor.enviar(Comando::Mudo(emissor, t.mudo));
                }
                Task::none()
            }
            Message::Solo(emissor) => {
                for t in &mut s.tiles {
                    let mudo = t.emissor != emissor;
                    if t.mudo != mudo {
                        t.mudo = mudo;
                        s.motor.enviar(Comando::Mudo(t.emissor, mudo));
                    }
                }
                Task::none()
            }
            Message::Convidar => {
                match motor::link_espectador(
                    &s.destino.servidor,
                    &s.destino.sala,
                    &s.destino.convite_espectador,
                ) {
                    Ok(link) => iced::clipboard::write::<Message>(link)
                        .chain(Task::done(Message::LinkCopiado)),
                    Err(e) => {
                        self.aviso = Some((e, agora));
                        Task::none()
                    }
                }
            }
            Message::LinkCopiado => {
                s.link_copiado = Some(agora);
                Task::perform(tokio::time::sleep(Duration::from_millis(2200)), |_| {
                    Message::Quadro(Instant::now())
                })
            }
            Message::EditarNome => {
                s.editando_nome = Some(s.destino.nome.clone());
                iced::widget::operation::focus(ui::ID_NOME)
            }
            Message::NomeEditado(v) => {
                if let Some(n) = &mut s.editando_nome {
                    *n = v.chars().take(40).collect();
                }
                Task::none()
            }
            Message::CancelarNome => {
                s.editando_nome = None;
                Task::none()
            }
            Message::SalvarNome => {
                let mut fechar_soltas = Vec::new();
                if let Some(n) = s.editando_nome.take() {
                    let n = n.trim().to_string();
                    if !n.is_empty() && n != s.destino.nome {
                        s.destino.nome = n.clone();
                        s.motor.enviar(Comando::Renomear(n.clone()));
                        s.tiles.clear();
                        s.destaque = None;
                        // Fecha janelas soltas remotas (serão desconectadas ao renomear)
                        let remotas: Vec<window::Id> = s
                            .soltas
                            .iter()
                            .filter_map(|(wid, j)| {
                                matches!(j.alvo, AlvoTile::Remoto(_)).then_some(*wid)
                            })
                            .collect();
                        for wid in remotas {
                            s.soltas.remove(&wid);
                            fechar_soltas.push(window::close(wid));
                        }
                        self.cfg.nome = n;
                        salvar = true;
                    }
                }
                Task::batch(fechar_soltas)
            }
            _ => Task::none(),
        };
        if salvar {
            self.salvar_cfg();
        }
        tarefa
    }

    fn iniciar_fonte(&mut self, fonte: Fonte) -> Task<Message> {
        let Tela::Sala(s) = &mut self.tela else {
            return Task::none();
        };
        let r = if fonte == Fonte::Camera {
            motor::RECURSOS.camera
        } else {
            motor::RECURSOS.transmitir
        };
        if let Err(e) = r {
            s.eu.canal_mut(fonte).erro = Some(e.into());
            self.avisar(e);
        } else if !s.pode_transmitir() {
            self.avisar(
                "Este convite só deixa assistir. Para transmitir, crie a sua sala ou peça um convite de emissor.",
            );
        } else if s.eu.canal(fonte).estado != EstadoEu::Fora {
            // já está abrindo ou no ar
        } else if fonte == Fonte::Tela && !motor::fonte_de_teste() {
            return Task::perform(motor::listar_telas(), Message::Telas);
        } else {
            self.transmitir(fonte, None);
        }
        Task::none()
    }

    fn transmitir(&mut self, fonte: Fonte, alvo: Option<motor::AlvoTela>) {
        let cfg_tx = &self.cfg.transmissao;
        let Tela::Sala(s) = &mut self.tela else {
            return;
        };
        if s.eu.canal(fonte).estado == EstadoEu::Fora {
            s.eu.canal_mut(fonte).estado = EstadoEu::Abrindo("Abrindo…");
            s.eu.canal_mut(fonte).erro = None;
            s.motor.enviar(Comando::Transmitir(PedidoTransmissao {
                fonte,
                alvo,
                conteudo: cfg_tx.conteudo,
                qualidade: cfg_tx.qualidade,
                programas: cfg_tx.programas.clone(),
                silenciado: cfg_tx.silenciado,
            }));
        }
    }

    fn view(&self, id: window::Id) -> Element<'_, Message> {
        ui::view(self, id)
    }
}

/// As recusas do servidor, em palavras de gente.
fn traduzir_recusa(m: &str) -> String {
    let l = m.to_lowercase();
    if l.contains("expir") {
        "O convite expirou. Peça um link novo a quem criou a sala.".into()
    } else if l.contains("convite") || l.contains("assinatura") {
        "O convite não vale para esta sala (ou a sala foi encerrada).".into()
    } else if l.contains("sala") && (l.contains("não existe") || l.contains("encerr")) {
        "Esta sala não existe mais.".into()
    } else if l.contains("cheia") || l.contains("cheio") {
        "A sala está cheia agora.".into()
    } else {
        format!("O servidor recusou a entrada: {m}")
    }
}
