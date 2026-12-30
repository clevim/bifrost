//! As telas: entrada e sala (cabeçalho, menu e palco), na estrutura da web de hoje.

use std::time::Instant;

use iced::widget::{
    button, canvas, column, container, responsive, row, scrollable, shader, slider, space, stack,
    svg, text, text_input, tooltip, Id,
};
use iced::{Alignment, Color, Element, Fill, Padding, Size};

use crate::config::{Conteudo, Qualidade, QUALIDADES_FIXAS};
use crate::enfeites::{self, Faixa, Varredura, Vu};
use crate::grafo::{self, Grafo};
use crate::logo::{Logo, LogoCanvas};
use crate::motor::{self, Fonte};
use crate::sala::{self, Conexao, EstadoEu, EstadoTile, Sala, Tile};
use crate::{icones, movimento, particulas, tema, video, App, Entrada, Message, Tela};

pub const ID_NOME: &str = "editar-nome";

type El<'a> = Element<'a, Message>;

pub fn view(app: &App) -> El<'_> {
    let corpo: El = match &app.tela {
        Tela::Entrada(e) => entrada(app, e),
        Tela::Sala(s) => tela_sala(app, s),
    };
    container(corpo)
        .width(Fill)
        .height(Fill)
        .style(tema::fundo_ceu)
        .into()
}

// ---------------------------------------------------------------- peças

fn icone(h: &svg::Handle, tamanho: f32, cor: Color) -> El<'static> {
    svg(h.clone())
        .width(tamanho)
        .height(tamanho)
        .style(move |_, _| svg::Style { color: Some(cor) })
        .into()
}

fn rotulo<'a>(t: impl text::IntoFragment<'a>) -> text::Text<'a> {
    text(t)
        .size(12.5)
        .color(tema::APAGADO)
        .font(tema::FONTE_500)
}

/// Botão largo com ícone e texto.
fn botao_largo<'a>(
    h: &svg::Handle,
    t: &'a str,
    cor: Color,
    estilo: fn(&iced::Theme, button::Status) -> button::Style,
    msg: Option<Message>,
) -> El<'a> {
    button(
        row![
            icone(h, 17.0, cor),
            text(t).size(14.5).font(tema::FONTE_600)
        ]
        .spacing(9)
        .align_y(Alignment::Center),
    )
    .width(Fill)
    .padding([10, 14])
    .style(estilo)
    .on_press_maybe(msg)
    .into()
}

fn botao_icone<'a>(h: &svg::Handle, dica: &'a str, ativo: bool, msg: Message) -> El<'a> {
    let b = button(icone(h, 16.0, if ativo { tema::FOCO } else { tema::GEADA }))
        .padding(6)
        .style(tema::botao_icone(ativo))
        .on_press(msg);
    tooltip(
        b,
        container(text(dica).size(12.5))
            .padding([4, 8])
            .style(tema::dica),
        tooltip::Position::Top,
    )
    .gap(6)
    .into()
}

fn bola<'a>(nome: &str, cor: Color, tamanho: f32) -> El<'a> {
    let inicial: String = nome
        .chars()
        .next()
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_default();
    container(text(inicial).size(tamanho * 0.46).font(tema::FONTE_600))
        .width(tamanho)
        .height(tamanho)
        .center_x(tamanho)
        .center_y(tamanho)
        .style(tema::bola(cor))
        .into()
}

fn chevron(aberto: bool) -> El<'static> {
    svg(icones::SETA.clone())
        .width(14)
        .height(14)
        .rotation(iced::Radians(if aberto {
            0.0
        } else {
            -std::f32::consts::FRAC_PI_2
        }))
        .style(|_, _| svg::Style {
            color: Some(tema::APAGADO),
        })
        .into()
}

fn titulo_secao<'a>(t: &'a str, n: Option<usize>, aberta: bool, msg: Option<Message>) -> El<'a> {
    let mut r = row![text(t).size(15).font(tema::FONTE_600).color(tema::GEADA)]
        .spacing(7)
        .align_y(Alignment::Center);
    if let Some(n) = n {
        r = r.push(
            text(n.to_string())
                .size(13)
                .color(tema::APAGADO)
                .font(tema::FONTE_500),
        );
    }
    if msg.is_some() {
        r = r.push(chevron(aberta));
    }
    r = r.push(space::horizontal());
    button(r)
        .padding([2, 0])
        .width(Fill)
        .style(tema::botao_titulo)
        .on_press_maybe(msg)
        .into()
}

/// Fundo de partículas. No ar, metade dos quadros (a GPU é do codificador).
fn particulas_fundo(app: &App, pausado: bool, no_ar: bool) -> El<'_> {
    shader(particulas::Fundo {
        pausado,
        reduzir: app.reduzir,
        fps: if no_ar { 30.0 } else { 60.0 },
    })
    .width(Fill)
    .height(Fill)
    .into()
}

fn logo_canvas(
    app: &App,
    largura: f32,
    altura: f32,
    no_ar: bool,
    ar_mudou: Option<Instant>,
) -> El<'_> {
    let logo = Logo {
        abertura: Some(app.aberto),
        ar: (ar_mudou, no_ar),
        reduzir: app.reduzir,
        cor: tema::GEADA,
    };
    canvas(LogoCanvas {
        logo,
        agora: app.agora,
    })
    .width(largura)
    .height(altura)
    .into()
}

fn caixa_aviso(t: &str, erro: bool) -> El<'_> {
    container(text(t).size(13.5))
        .padding([8, 12])
        .width(Fill)
        .style(if erro { tema::erro_caixa } else { tema::aviso })
        .into()
}

// ---------------------------------------------------------------- entrada

fn campo<'a>(
    titulo: &'a str,
    valor: &'a str,
    dica: &'a str,
    msg: fn(String) -> Message,
    ao_enviar: Option<Message>,
) -> El<'a> {
    column![
        rotulo(titulo),
        text_input(dica, valor)
            .on_input(msg)
            .on_submit_maybe(ao_enviar)
            .padding([10, 12])
            .size(15)
            .style(tema::campo),
    ]
    .spacing(6)
    .into()
}

fn entrada<'a>(app: &'a App, e: &'a Entrada) -> El<'a> {
    let pronto = !e.ocupado;
    let mut form = column![
        container(logo_canvas(app, 200.0, 134.0, false, None)).center_x(Fill),
        column![
            text("Bifröst").size(26).font(tema::FONTE_700),
            text("Tela, som e câmera, direto para quem você chamar.")
                .size(14.5)
                .color(tema::APAGADO)
                .width(Fill)
                .align_x(Alignment::Center),
        ]
        .spacing(2)
        .align_x(Alignment::Center)
        .width(Fill),
        campo(
            "Servidor",
            &e.servidor,
            "https://bifrost.exemplo.com",
            Message::Servidor,
            None
        ),
        campo(
            "Seu nome",
            &e.nome,
            "Como os outros vão ver você",
            Message::Nome,
            None
        ),
        campo(
            "Convite",
            &e.colar,
            "Cole aqui o link que você recebeu",
            Message::Colar,
            pronto.then_some(Message::Entrar),
        ),
    ]
    .spacing(14);

    if let Some(err) = &e.erro {
        form = form.push(caixa_aviso(err, true));
    }

    let botoes = row![
        button(
            text(if e.ocupado { "Entrando…" } else { "Entrar" })
                .size(15)
                .font(tema::FONTE_600)
                .width(Fill)
                .align_x(Alignment::Center)
        )
        .width(Fill)
        .padding([11, 14])
        .style(tema::botao_principal)
        .on_press_maybe((pronto && !e.colar.trim().is_empty()).then_some(Message::Entrar)),
        button(
            row![
                icone(&icones::MAIS, 16.0, tema::GEADA),
                text("Criar sala").size(15).font(tema::FONTE_600)
            ]
            .spacing(8)
            .align_y(Alignment::Center)
        )
        .padding([11, 16])
        .style(tema::botao)
        .on_press_maybe(pronto.then_some(Message::CriarSala)),
    ]
    .spacing(10);
    form = form.push(botoes);

    if let Some(u) = &app.cfg.ultima_sala {
        let dono = if u.convite_emissor.is_some() {
            " (sua)"
        } else {
            ""
        };
        form = form.push(
            row![
                text(format!("Última sala: {}{dono}", u.sala))
                    .size(13.5)
                    .color(tema::APAGADO),
                space::horizontal(),
                button(text("Entrar de novo").size(13.5).font(tema::FONTE_600))
                    .padding(0)
                    .style(tema::botao_link)
                    .on_press_maybe(pronto.then_some(Message::UltimaSala)),
            ]
            .align_y(Alignment::Center),
        );
    }

    let access_titulo = if app.cfg.access.vazio() && e.access_id.is_empty() {
        "Cloudflare Access (para criar salas e transmitir)"
    } else {
        "Cloudflare Access: service token definido"
    };
    let mut access = column![button(
        row![
            chevron(e.mostrar_access),
            text(access_titulo).size(13).color(tema::APAGADO)
        ]
        .spacing(6)
        .align_y(Alignment::Center)
    )
    .padding(0)
    .style(tema::botao_titulo)
    .on_press(Message::MostrarAccess)]
    .spacing(10);
    if e.mostrar_access {
        access = access.push(campo(
            "Client ID",
            &e.access_id,
            "…access",
            Message::AccessId,
            None,
        ));
        access = access.push(
            column![
                rotulo("Client Secret"),
                text_input("guardado só neste computador", &e.access_segredo)
                    .secure(true)
                    .on_input(Message::AccessSegredo)
                    .padding([10, 12])
                    .size(15)
                    .style(tema::campo),
            ]
            .spacing(6),
        );
    }
    form = form.push(access);

    let cartao = container(form)
        .padding(Padding::from([26, 28]))
        .width(440)
        .style(tema::cartao_entrada);
    stack![
        particulas_fundo(app, app.minimizada, false),
        container(scrollable(container(cartao).center_x(Fill).padding(24)).style(tema::rolagem))
            .center(Fill),
    ]
    .into()
}

// ---------------------------------------------------------------- sala

fn tela_sala<'a>(app: &'a App, s: &'a Sala) -> El<'a> {
    if let Some(e) = s.cheia {
        if let Some(t) = s.tiles.iter().find(|t| t.emissor == e) {
            return container(tile(app, s, t, true))
                .width(Fill)
                .height(Fill)
                .style(tema::palco)
                .into();
        }
    }
    // O aviso tem sempre o seu lugar na coluna (vazio quando não há aviso). O iced casa o
    // estado dos widgets pela posição: se o aviso entrasse e saísse da lista, tudo o que
    // vem depois dele (o grafo vivo, a rolagem do menu, os campos) perderia o estado e
    // recomeçaria do zero a cada aviso.
    let aviso: El = match &app.aviso {
        Some((t, _)) => container(
            button(text(t).size(13.5).color(tema::ALERTA))
                .padding([8, 14])
                .width(Fill)
                .style(|_, _| button::Style {
                    background: Some(tema::AVISO_FUNDO.into()),
                    text_color: tema::ALERTA,
                    ..Default::default()
                })
                .on_press(Message::FecharAviso),
        )
        .width(Fill)
        .into(),
        None => space::horizontal().into(),
    };
    column![
        cabecalho(app, s),
        faixa(app, s),
        aviso,
        row![
            menu(app, s),
            container(space::vertical())
                .width(1)
                .height(Fill)
                .style(tema::linha),
            palco(app, s),
        ]
        .height(Fill),
    ]
    .into()
}

fn medidas_texto(s: &Sala) -> (String, Color) {
    if s.eu.no_ar() {
        let m = &s.eu.medidas;
        let mut partes = Vec::new();
        if let Some((w, h)) = m.resolucao.filter(|(w, h)| *w > 0 && *h > 0) {
            partes.push(format!("{w}×{h}"));
        }
        partes.push(format!("{:.1} Mbps", m.kbps as f32 / 1000.0));
        partes.push(format!("{} assistindo", m.assistindo));
        if let Some(v) = &m.via {
            partes.push(format!("via {v}"));
        }
        if let Some(p) = &m.problema {
            partes.push(p.clone());
            return (partes.join(" · "), tema::ALERTA);
        }
        return (partes.join(" · "), tema::MEDIDAS);
    }
    match &s.con {
        Conexao::Conectando(1) => ("conectando…".into(), tema::APAGADO),
        Conexao::Conectando(n) => (format!("reconectando… (tentativa {n})"), tema::ALERTA),
        Conexao::NaSala => (format!("sala {}", s.destino.sala), tema::APAGADO),
        Conexao::Caiu(_) => ("sem conexão, tentando de novo…".into(), tema::ALERTA),
        Conexao::Recusado(m) => (m.clone(), tema::ERRO),
    }
}

fn cabecalho<'a>(app: &'a App, s: &'a Sala) -> El<'a> {
    let (med, cor) = medidas_texto(s);
    container(
        row![
            logo_canvas(app, 36.0, 24.0, s.eu.no_ar(), s.ar_mudou),
            text("Bifröst").size(17).font(tema::FONTE_600),
            space::horizontal(),
            text(med).size(13).color(cor).font(tema::FONTE_500),
        ]
        .spacing(10)
        .align_y(Alignment::Center),
    )
    .padding([0, 16])
    .height(50)
    .center_y(50)
    .style(tema::cabecalho)
    .into()
}

fn faixa<'a>(app: &'a App, s: &'a Sala) -> El<'a> {
    let p = enfeites::quanto(
        s.ar_mudou,
        s.eu.no_ar(),
        app.agora,
        0.6,
        app.reduzir,
        enfeites::curva_faixa,
    );
    canvas(Faixa { progresso: p }).width(Fill).height(2).into()
}

fn menu<'a>(app: &'a App, s: &'a Sala) -> El<'a> {
    let conteudo = column![sua_tela(app, s), ao_vivo(app, s), na_sala(app, s)]
        .spacing(22)
        .padding(Padding {
            top: 16.0,
            right: 18.0,
            bottom: 18.0,
            left: 16.0,
        });
    container(scrollable(conteudo).height(Fill).style(tema::rolagem))
        .width(300)
        .height(Fill)
        .style(tema::menu)
        .into()
}

fn sua_tela<'a>(app: &'a App, s: &'a Sala) -> El<'a> {
    let no_ar = s.eu.no_ar();
    let tx = &app.cfg.transmissao;
    let selo = container(
        text(if no_ar { "no ar" } else { "fora do ar" })
            .size(12)
            .font(tema::FONTE_600),
    )
    .padding([2, 9])
    .style(tema::selo(no_ar));
    let titulo = button(
        row![
            text("Sua tela")
                .size(15)
                .font(tema::FONTE_600)
                .color(tema::GEADA),
            chevron(!s.recolhida_tela),
            space::horizontal(),
            selo,
        ]
        .spacing(7)
        .align_y(Alignment::Center),
    )
    .padding(0)
    .width(Fill)
    .style(tema::botao_titulo)
    .on_press(Message::RecolherTela);

    let mut c = column![titulo].spacing(12);
    if !s.recolhida_tela {
        // som: VU (no ar), o que vai junto e o silenciar
        let mut som = column![].spacing(6);
        let descricao = if motor::RECURSOS.som_por_programa.is_ok() {
            s.eu.som.as_str()
        } else {
            "Indisponível aqui"
        };
        som = som.push(rotulo("Som"));
        som = som.push(
            row![
                button(
                    row![
                        text(descricao).size(13.5).color(tema::GEADA).width(Fill),
                        chevron(s.programas_abertos),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center)
                )
                .padding([4, 6])
                .width(Fill)
                .style(tema::botao_linha(false))
                .on_press(Message::AbrirProgramas),
                botao_icone(
                    if tx.silenciado {
                        &icones::MUDO
                    } else {
                        &icones::SOM
                    },
                    if tx.silenciado {
                        "Voltar o som"
                    } else {
                        "Silenciar"
                    },
                    tx.silenciado,
                    Message::Silenciar,
                ),
            ]
            .spacing(4)
            .align_y(Alignment::Center),
        );
        if no_ar {
            som = som.push(
                canvas(Vu {
                    nivel: s.eu.vu,
                    mudo: tx.silenciado,
                })
                .width(Fill)
                .height(5),
            );
        }
        if s.programas_abertos {
            som = som.push(programas(app, s));
        }
        c = c.push(som);

        if let EstadoEu::Abrindo(t) = &s.eu.estado {
            c = c.push(text(*t).size(13).color(tema::APAGADO));
        }
        if let Some(e) = &s.eu.erro {
            c = c.push(caixa_aviso(e, true));
        }

        let pode = s.pode_transmitir() && s.con == Conexao::NaSala;
        let transmitir = motor::RECURSOS.transmitir.is_ok();
        let principal = match &s.eu.estado {
            EstadoEu::NoAr => botao_largo(
                &icones::PARAR,
                "Parar de compartilhar",
                tema::ERRO,
                tema::botao_parar,
                Some(Message::PararCompartilhar),
            ),
            EstadoEu::Parando => botao_largo(
                &icones::PARAR,
                "Parando…",
                tema::ERRO,
                tema::botao_parar,
                None,
            ),
            EstadoEu::Abrindo(_) => botao_largo(
                &icones::PARAR,
                "Cancelar",
                tema::ERRO,
                tema::botao_parar,
                Some(Message::PararCompartilhar),
            ),
            EstadoEu::Fora => botao_largo(
                &icones::TELA,
                "Compartilhar minha tela",
                tema::CHAO,
                tema::botao_principal,
                (pode && transmitir).then_some(Message::Compartilhar(Fonte::Tela)),
            ),
        };
        c = c.push(principal);
        // ver/esconder o próprio tile no palco (como no Discord)
        if let (true, Some(camera)) = (s.eu.no_ar(), s.motor.transmitindo()) {
            let vendo = s.motor.vista_propria().is_some();
            let t = match (camera, vendo) {
                (true, true) => "Esconder minha câmera",
                (true, false) => "Ver minha câmera",
                (false, true) => "Esconder minha transmissão",
                (false, false) => "Ver minha transmissão",
            };
            c = c.push(botao_largo(
                if camera { &icones::CAM } else { &icones::TELA },
                t,
                tema::GEADA,
                tema::botao,
                Some(Message::VerPropria(!vendo)),
            ));
        }
        if s.eu.estado == EstadoEu::Fora {
            c = c.push(botao_largo(
                &icones::CAM,
                "Câmera",
                tema::GEADA,
                tema::botao,
                (pode && motor::RECURSOS.camera.is_ok())
                    .then_some(Message::Compartilhar(Fonte::Camera)),
            ));
        }
        if let Err(m) = motor::RECURSOS.transmitir {
            c = c.push(text(m).size(12.5).color(tema::APAGADO));
        } else if !s.pode_transmitir() {
            c = c.push(
                text("Este convite só deixa assistir. Para transmitir, crie a sua sala ou peça um convite de emissor.")
                    .size(12.5)
                    .color(tema::APAGADO),
            );
        }

        // Conteúdo e qualidade (valem para a próxima vez que você entrar no ar)
        let opcao = |t: &'static str, c: Conteudo| {
            button(
                text(t)
                    .size(13)
                    .font(tema::FONTE_500)
                    .width(Fill)
                    .align_x(Alignment::Center),
            )
            .width(Fill)
            .padding([7, 6])
            .style(tema::botao_opcao(tx.conteudo == c))
            .on_press(Message::Conteudo(c))
        };
        c = c.push(
            column![
                rotulo("Conteúdo"),
                row![
                    opcao("Jogo ou vídeo", Conteudo::Jogo),
                    opcao("Texto ou código", Conteudo::Texto)
                ]
                .spacing(6),
            ]
            .spacing(6),
        );
        let mut q = column![
            rotulo("Qualidade"),
            button(
                row![
                    text(tx.qualidade.rotulo()).size(13.5).width(Fill),
                    chevron(s.qualidades_abertas)
                ]
                .align_y(Alignment::Center)
            )
            .width(Fill)
            .padding([8, 10])
            .style(tema::botao)
            .on_press(Message::AbrirQualidades),
        ]
        .spacing(6);
        if s.qualidades_abertas {
            let mut lista = column![].spacing(2);
            let todas = std::iter::once(Qualidade::Automatica).chain(QUALIDADES_FIXAS.iter().map(
                |(fps, kbps)| Qualidade::Fixa {
                    fps: *fps,
                    kbps: *kbps,
                },
            ));
            for opcao in todas {
                let marcada = opcao == tx.qualidade;
                lista = lista.push(
                    button(
                        row![
                            text(opcao.rotulo()).size(13.5).width(Fill),
                            if marcada {
                                icone(&icones::CHECK, 14.0, tema::FOCO)
                            } else {
                                space().width(14).into()
                            }
                        ]
                        .align_y(Alignment::Center),
                    )
                    .width(Fill)
                    .padding([6, 10])
                    .style(tema::botao_linha(marcada))
                    .on_press(Message::Qualidade(opcao)),
                );
            }
            q = q.push(container(lista).padding(4).style(tema::cartao));
            if no_ar {
                q = q.push(
                    text("Vale a partir da próxima vez que você entrar no ar.")
                        .size(12)
                        .color(tema::APAGADO),
                );
            }
        }
        c = c.push(q);
    }

    let p = enfeites::quanto(
        s.ar_mudou,
        no_ar,
        app.agora,
        0.8,
        app.reduzir,
        movimento::sai,
    );
    stack![
        container(c).padding(14).width(Fill).style(tema::cartao),
        canvas(Varredura { progresso: p }).width(Fill).height(Fill),
    ]
    .into()
}

fn programas<'a>(app: &'a App, s: &'a Sala) -> El<'a> {
    let escolhidos = &app.cfg.transmissao.programas;
    let mut l = column![].spacing(2);
    let marca = |marcado: bool| -> El<'static> {
        let caixa = container(if marcado {
            icone(&icones::CHECK, 12.0, tema::CHAO)
        } else {
            space().into()
        })
        .width(16)
        .height(16)
        .center_x(16)
        .center_y(16)
        .style(move |_: &iced::Theme| container::Style {
            background: Some(if marcado { tema::FOCO } else { tema::CHAO }.into()),
            border: iced::border::rounded(4)
                .color(if marcado {
                    tema::FOCO
                } else {
                    tema::BORDA_HOVER
                })
                .width(1.0),
            ..Default::default()
        });
        caixa.into()
    };
    l = l.push(
        button(
            row![
                marca(escolhidos.is_empty()),
                text("Todos, menos o Discord").size(13.5)
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
        .width(Fill)
        .padding([5, 6])
        .style(tema::botao_linha(false))
        .on_press(Message::TodosProgramas),
    );
    match &s.programas {
        None => {
            l = l.push(
                text("Procurando programas com som…")
                    .size(12.5)
                    .color(tema::APAGADO),
            )
        }
        Some(Err(e)) => l = l.push(text(e.as_str()).size(12.5).color(tema::ALERTA)),
        Some(Ok(v)) if v.is_empty() && escolhidos.is_empty() => {
            l = l.push(
                text("Nenhum programa tocando som agora.")
                    .size(12.5)
                    .color(tema::APAGADO),
            );
        }
        Some(Ok(v)) => {
            // os escolhidos que não estão tocando agora continuam na lista
            let mut itens: Vec<(String, String, Option<String>)> = v
                .iter()
                .map(|p| (p.chave.clone(), p.nome.clone(), p.midia.clone()))
                .collect();
            for e in escolhidos {
                if !itens.iter().any(|(k, _, _)| k == e) {
                    itens.push((e.clone(), e.clone(), Some("sem som agora".into())));
                }
            }
            for (chave, nome, midia) in itens {
                let marcado = escolhidos.contains(&chave);
                let mut nomes = column![text(nome).size(13.5)];
                if let Some(m) = midia.filter(|m| !m.is_empty()) {
                    nomes = nomes.push(
                        text(m)
                            .size(11.5)
                            .color(tema::APAGADO)
                            .wrapping(text::Wrapping::None),
                    );
                }
                l = l.push(
                    button(
                        row![marca(marcado), nomes.width(Fill).clip(true)]
                            .spacing(8)
                            .align_y(Alignment::Center),
                    )
                    .width(Fill)
                    .padding([5, 6])
                    .style(tema::botao_linha(false))
                    .on_press(Message::AlternarPrograma(chave)),
                );
            }
        }
    }
    container(l)
        .padding(4)
        .width(Fill)
        .style(|_: &iced::Theme| container::Style {
            background: Some(tema::CHAO.into()),
            border: iced::border::rounded(8).color(tema::LINHA).width(1.0),
            ..Default::default()
        })
        .into()
}

/// "chega": entra deslizando 8 px da esquerda e aparecendo (.4 s).
fn chega(app: &App, desde: Instant) -> f32 {
    movimento::progresso(desde, app.agora, 0.4, app.reduzir)
}

fn ao_vivo<'a>(app: &'a App, s: &'a Sala) -> El<'a> {
    let outras: Vec<_> = s.outras().collect();
    let mut c = column![titulo_secao(
        "Ao vivo",
        Some(outras.len()),
        !s.recolhida_ao_vivo,
        Some(Message::RecolherAoVivo)
    )]
    .spacing(8);
    if s.recolhida_ao_vivo {
        return c.into();
    }
    if outras.is_empty() {
        c = c.push(
            text("Ninguém transmitindo.")
                .size(13.5)
                .color(tema::APAGADO),
        );
    }
    for (emissor, t) in outras {
        let dono = s.dono(*emissor);
        let cor = tema::cor_de(&dono.to_string());
        let vendo = s.assistindo(*emissor);
        let p = chega(app, t.desde);
        let detalhe = match (t.altura, vendo) {
            (Some(h), true) => format!("{h}p · assistindo"),
            (None, true) => "assistindo".to_string(),
            (Some(h), false) => format!("{h}p"),
            (None, false) => "clique para assistir".to_string(),
        };
        let linha = row![
            container(space().width(8).height(8)).style(move |_: &iced::Theme| container::Style {
                background: Some(tema::alfa(cor, p).into()),
                border: iced::border::rounded(4),
                ..Default::default()
            }),
            column![
                text(t.nome.as_str())
                    .size(14)
                    .font(tema::FONTE_500)
                    .color(tema::alfa(tema::GEADA, p)),
                text(detalhe).size(12).color(tema::alfa(tema::APAGADO, p)),
            ]
            .width(Fill),
            icone(
                if vendo { &icones::X } else { &icones::TELA },
                15.0,
                tema::alfa(tema::APAGADO, p)
            ),
        ]
        .spacing(10)
        .align_y(Alignment::Center);
        c = c.push(
            button(linha)
                .width(Fill)
                .padding(Padding {
                    top: 6.0,
                    bottom: 6.0,
                    left: 8.0 - 8.0 * (1.0 - p),
                    right: 8.0,
                })
                .style(tema::botao_linha(vendo))
                .on_press(if vendo {
                    Message::Fechar(*emissor)
                } else {
                    Message::Assistir(*emissor)
                }),
        );
    }
    c.into()
}

fn na_sala<'a>(app: &'a App, s: &'a Sala) -> El<'a> {
    let gente = s.gente();
    let mut c = column![titulo_secao("Na sala", Some(gente.len()), true, None)].spacing(6);
    for (id, p) in gente {
        let voce = Some(id) == s.voce;
        let cor = tema::cor_de(&id.to_string());
        let a = chega(app, p.chegou);
        let telas = s.telas_de(id);
        let mut linha = row![bola(&p.nome, cor, 28.0)]
            .spacing(10)
            .align_y(Alignment::Center);
        match (&s.editando_nome, voce) {
            (Some(n), true) => {
                linha = linha
                    .push(
                        text_input("Seu nome", n)
                            .id(Id::new(ID_NOME))
                            .on_input(Message::NomeEditado)
                            .on_submit(Message::SalvarNome)
                            .padding([5, 8])
                            .size(14)
                            .style(tema::campo),
                    )
                    .push(botao_icone(
                        &icones::CHECK,
                        "Salvar",
                        false,
                        Message::SalvarNome,
                    ))
                    .push(botao_icone(
                        &icones::X,
                        "Cancelar",
                        false,
                        Message::CancelarNome,
                    ));
            }
            _ => {
                linha = linha.push(
                    text(p.nome.as_str())
                        .size(14)
                        .font(tema::FONTE_500)
                        .color(tema::alfa(tema::GEADA, a))
                        .wrapping(text::Wrapping::None),
                );
                if voce {
                    linha = linha.push(
                        container(text("você").size(11.5).font(tema::FONTE_600))
                            .padding([1, 7])
                            .style(|_: &iced::Theme| container::Style {
                                background: Some(tema::SUP2.into()),
                                text_color: Some(tema::APAGADO),
                                border: iced::border::rounded(999),
                                ..Default::default()
                            }),
                    );
                }
                linha = linha.push(space::horizontal());
                for (_, t) in &telas {
                    let _ = t;
                    linha = linha.push(icone(&icones::TELA, 14.0, cor));
                }
                if voce && s.eu.no_ar() && telas.is_empty() {
                    linha = linha.push(icone(&icones::TELA, 14.0, cor));
                }
                if voce {
                    linha = linha.push(botao_icone(
                        &icones::LAPIS,
                        "Mudar nome",
                        false,
                        Message::EditarNome,
                    ));
                }
            }
        }
        c = c.push(
            container(linha)
                .padding(Padding {
                    top: 4.0,
                    bottom: 4.0,
                    left: 6.0 - 8.0 * (1.0 - a),
                    right: 4.0,
                })
                .width(Fill)
                .style(tema::item(false, 1.0)),
        );
    }
    let copiado = s
        .link_copiado
        .is_some_and(|t| movimento::decorrido(t, app.agora) < 2.0);
    c = c.push(space().height(4));
    c = c.push(
        row![
            button(
                row![
                    icone(
                        if copiado {
                            &icones::CHECK
                        } else {
                            &icones::ELO
                        },
                        15.0,
                        if copiado { tema::OK } else { tema::GEADA }
                    ),
                    text(if copiado { "Link copiado" } else { "Convidar" })
                        .size(13.5)
                        .font(tema::FONTE_600)
                ]
                .spacing(7)
                .align_y(Alignment::Center)
            )
            .width(Fill)
            .padding([8, 10])
            .style(tema::botao)
            .on_press(Message::Convidar),
            button(
                row![
                    icone(&icones::PORTA, 15.0, tema::GEADA),
                    text("Trocar sala").size(13.5).font(tema::FONTE_600)
                ]
                .spacing(7)
                .align_y(Alignment::Center)
            )
            .width(Fill)
            .padding([8, 10])
            .style(tema::botao)
            .on_press(Message::TrocarSala),
        ]
        .spacing(8),
    );
    c.into()
}

// ---------------------------------------------------------------- palco

/// A mensagem do palco vazio (título e texto), como na web.
pub fn mensagem_do_palco(s: &Sala) -> (String, &'static str) {
    match s.outras().count() {
        0 if s.eu.no_ar() => (
            "Você está no ar".into(),
            "Quem estiver na sala pode assistir. As telas dos outros aparecem aqui.",
        ),
        0 => (
            "A ponte está vazia".into(),
            "Quando alguém compartilhar a tela, ela aparece aqui. Ou comece você.",
        ),
        n => (
            if n == 1 {
                "Uma tela no ar".into()
            } else {
                format!("{n} telas no ar")
            },
            "Clique numa para assistir. Dá para abrir várias ao mesmo tempo.",
        ),
    }
}

pub fn titulo_do_palco(s: &Sala) -> String {
    mensagem_do_palco(s).0
}

fn palco<'a>(app: &'a App, s: &'a Sala) -> El<'a> {
    if s.tiles.is_empty() && s.motor.vista_propria().is_none() {
        let (titulo, sub) = mensagem_do_palco(s);
        let sub = sub.to_string();
        let mensagem_desde = if s.mensagem.0 == titulo {
            s.mensagem.1
        } else {
            app.agora
        };
        let gente = s.gente();
        let ids: Vec<motor::PeerId> = gente.iter().map(|(id, _)| *id).collect();
        let nos = gente
            .into_iter()
            .map(|(id, p)| {
                let voce = Some(id) == s.voce;
                let mut telas: Vec<grafo::Satelite> = s
                    .telas_de(id)
                    .into_iter()
                    .map(|(e, t)| grafo::Satelite {
                        emissor: e,
                        camera: false,
                        altura: t.altura,
                        nasceu: t.desde,
                        sua: false,
                        assistindo: s.assistindo(e),
                        vendo: Vec::new(),
                    })
                    .collect();
                if voce && s.eu.no_ar() {
                    telas.push(grafo::Satelite {
                        emissor: s.eu.meu_emissor.unwrap_or(u32::MAX),
                        camera: s.eu.fonte == Fonte::Camera,
                        altura: s.eu.medidas.resolucao.map(|(_, h)| h),
                        nasceu: s.ar_mudou.unwrap_or(app.agora),
                        sua: true,
                        assistindo: false,
                        vendo: s
                            .eu
                            .medidas
                            .quem
                            .iter()
                            .filter_map(|q| ids.iter().position(|i| i == q))
                            .collect(),
                    });
                }
                grafo::No {
                    id,
                    nome: p.nome.clone(),
                    cor: tema::cor_de(&id.to_string()),
                    voce,
                    chegou: p.chegou,
                    telas,
                }
            })
            .collect();
        // Só para quando a janela não aparece. Perder o foco (clicar em outra janela) não
        // pausa nada: a janela continua à vista e tem de continuar viva.
        let pausado = app.minimizada;
        let g = Grafo {
            nos,
            titulo,
            subtitulo: sub,
            mensagem_desde,
            reduzir: app.reduzir,
            pausado,
        };
        return container(stack![
            particulas_fundo(app, pausado, s.eu.no_ar()),
            canvas(g).width(Fill).height(Fill)
        ])
        .width(Fill)
        .height(Fill)
        .style(tema::palco)
        .into();
    }

    let conteudo: El = responsive(move |tamanho: Size| grade_de_tiles(app, s, tamanho)).into();
    container(conteudo)
        .padding(12)
        .width(Fill)
        .height(Fill)
        .style(tema::palco)
        .into()
}

fn grade_de_tiles<'a>(app: &'a App, s: &'a Sala, tamanho: Size) -> El<'a> {
    const ESPACO: f32 = 10.0;
    let propria = s.motor.vista_propria();
    if let Some(d) = s.destaque.filter(|d| s.assistindo(*d)) {
        // destaque: uma grande, as outras numa tira ao lado
        let resto: Vec<&Tile> = s.tiles.iter().filter(|t| t.emissor != d).collect();
        let grande = s
            .tiles
            .iter()
            .find(|t| t.emissor == d)
            .map(|t| tile(app, s, t, false));
        let Some(grande) = grande else {
            return space().into();
        };
        if resto.is_empty() && propria.is_none() {
            return container(grande).center(Fill).into();
        }
        let tira_w = (tamanho.width * 0.2).clamp(180.0, 300.0);
        let mut tira = column![].spacing(ESPACO);
        if let Some(v) = propria {
            tira = tira.push(
                container(tile_proprio(app, s, v))
                    .width(tira_w)
                    .height(tira_w * 9.0 / 16.0),
            );
        }
        for t in resto {
            tira = tira.push(
                container(tile(app, s, t, false))
                    .width(tira_w)
                    .height(tira_w * 9.0 / 16.0),
            );
        }
        return row![
            container(grande).width(Fill).height(Fill),
            scrollable(tira).width(tira_w).style(tema::rolagem),
        ]
        .spacing(ESPACO)
        .into();
    }
    let n = s.tiles.len() + usize::from(propria.is_some());
    let (colunas, w, h) = sala::grade(n, tamanho.width, tamanho.height, ESPACO);
    // o seu primeiro, depois quem você assiste
    let mut itens: Vec<El<'a>> = Vec::with_capacity(n);
    if let Some(v) = propria {
        itens.push(tile_proprio(app, s, v));
    }
    itens.extend(s.tiles.iter().map(|t| tile(app, s, t, false)));
    let mut linhas = column![].spacing(ESPACO).align_x(Alignment::Center);
    let mut itens = itens.into_iter().peekable();
    while itens.peek().is_some() {
        let mut r = row![].spacing(ESPACO);
        for e in itens.by_ref().take(colunas.max(1)) {
            r = r.push(container(e).width(w).height(h));
        }
        linhas = linhas.push(r);
    }
    container(linhas).center(Fill).into()
}

/// O seu tile: a sua câmera (espelhada, como num espelho; quem assiste vê normal) ou a
/// sua transmissão, direto do ramo local da pipeline (sem rede, sem codificar de novo).
/// Sem som: tocar o próprio áudio daria eco.
fn tile_proprio<'a>(app: &'a App, s: &'a Sala, v: motor::VistaPropria) -> El<'a> {
    let cor = s
        .voce
        .map(|id| tema::cor_de(&id.to_string()))
        .unwrap_or(tema::GEADA);
    let imagem = shader(video::Tela {
        painel: v.painel,
        criado: v.desde,
        espelhar: v.camera,
        reduzir: app.reduzir,
    })
    .width(Fill)
    .height(Fill);
    let selo = container(text("você").size(12).font(tema::FONTE_600))
        .padding([2, 9])
        .style(tema::selo(true));
    let barra = container(
        row![
            container(space().width(8).height(8)).style(move |_: &iced::Theme| container::Style {
                background: Some(cor.into()),
                border: iced::border::rounded(4),
                ..Default::default()
            }),
            text(if v.camera { "Sua câmera" } else { "Sua tela" })
                .size(14)
                .font(tema::FONTE_600)
                .wrapping(text::Wrapping::None),
            selo,
            text("só você vê, sem som")
                .size(12.5)
                .color(tema::MEDIDAS)
                .wrapping(text::Wrapping::None),
            space::horizontal(),
            botao_icone(
                &icones::X,
                "Esconder (você continua no ar)",
                false,
                Message::VerPropria(false),
            ),
        ]
        .spacing(9)
        .align_y(Alignment::Center),
    )
    .padding(Padding {
        top: 22.0,
        bottom: 6.0,
        left: 12.0,
        right: 6.0,
    })
    .width(Fill)
    .style(tema::barra_tile);
    container(stack![imagem, column![space::vertical(), barra]])
        .width(Fill)
        .height(Fill)
        .padding(1)
        .clip(true)
        .style(tema::moldura_tile(false))
        .into()
}

fn medidas_tile(t: &Tile) -> String {
    match &t.estado {
        EstadoTile::Conectando => "conectando…".into(),
        EstadoTile::Conectado => "conectado, esperando a imagem…".into(),
        EstadoTile::SemSinal => "sem sinal, reconectando…".into(),
        EstadoTile::Erro(e) => e.clone(),
        EstadoTile::Recebendo if t.fps <= 0.0 => "recebendo…".into(),
        EstadoTile::Recebendo => {
            let mut p = vec![
                format!("{:.0} fps", t.fps),
                format!("{:.1} Mbps", t.kbps as f32 / 1000.0),
            ];
            if let Some(r) = t.rtt_ms {
                p.push(format!("{r:.0} ms"));
            }
            p.push("UDP".into());
            p.join(" · ")
        }
    }
}

fn tile<'a>(app: &'a App, s: &'a Sala, t: &'a Tile, cheia: bool) -> El<'a> {
    let nome = s
        .no_ar
        .get(&t.emissor)
        .map(|x| x.nome.as_str())
        .unwrap_or("…");
    let cor = tema::cor_de(&s.dono(t.emissor).to_string());
    let e = t.emissor;
    let imagem = shader(video::Tela {
        painel: t.painel.clone(),
        criado: t.criado,
        espelhar: false,
        reduzir: app.reduzir,
    })
    .width(Fill)
    .height(Fill);

    let mut controles = row![].spacing(2).align_y(Alignment::Center);
    if t.com_som {
        controles = controles
            .push(botao_icone(
                if t.mudo { &icones::MUDO } else { &icones::SOM },
                if t.mudo { "Voltar o som" } else { "Silenciar" },
                t.mudo,
                Message::Mudo(e),
            ))
            .push(
                slider(0.0..=1.0, if t.mudo { 0.0 } else { t.volume }, move |v| {
                    Message::Volume(e, v)
                })
                .step(0.01_f32)
                .width(84)
                .style(tema::volume),
            )
            .push(botao_icone(
                &icones::SOLO,
                "Ouvir só esta (silencia as outras)",
                false,
                Message::Solo(e),
            ));
    }
    if !cheia {
        controles = controles.push(botao_icone(
            &icones::DESTAQUE,
            "Destacar (as outras vão para o lado)",
            s.destaque == Some(e),
            Message::Destacar(e),
        ));
    }
    controles = controles
        .push(botao_icone(
            &icones::CHEIA,
            if cheia {
                "Sair da tela cheia"
            } else {
                "Tela cheia"
            },
            cheia,
            Message::TelaCheia(e),
        ))
        .push(botao_icone(&icones::X, "Fechar", false, Message::Fechar(e)));

    let barra = container(
        row![
            container(space().width(8).height(8)).style(move |_: &iced::Theme| container::Style {
                background: Some(cor.into()),
                border: iced::border::rounded(4),
                ..Default::default()
            }),
            text(nome)
                .size(14)
                .font(tema::FONTE_600)
                .wrapping(text::Wrapping::None),
            text(medidas_tile(t))
                .size(12.5)
                .color(if matches!(t.estado, EstadoTile::Erro(_)) {
                    tema::ERRO
                } else {
                    tema::MEDIDAS
                })
                .wrapping(text::Wrapping::None),
            space::horizontal(),
            controles,
        ]
        .spacing(9)
        .align_y(Alignment::Center),
    )
    .padding(Padding {
        top: 22.0,
        bottom: 6.0,
        left: 12.0,
        right: 6.0,
    })
    .width(Fill)
    .style(tema::barra_tile);

    let mut camadas = stack![imagem];
    if t.estado != EstadoTile::Recebendo {
        camadas = camadas.push(
            container(
                column![
                    bola(nome, cor, 44.0),
                    text(medidas_tile(t)).size(13.5).color(tema::APAGADO),
                ]
                .spacing(10)
                .align_x(Alignment::Center),
            )
            .center(Fill),
        );
    }
    camadas = camadas.push(column![space::vertical(), barra]);
    if t.com_som && !t.mudo {
        camadas = camadas.push(column![
            space::vertical(),
            canvas(Vu {
                nivel: t.nivel,
                mudo: false
            })
            .width(Fill)
            .height(2)
        ]);
    }
    container(camadas)
        .width(Fill)
        .height(Fill)
        .padding(1)
        .clip(true)
        .style(tema::moldura_tile(s.destaque == Some(e) && !cheia))
        .into()
}
