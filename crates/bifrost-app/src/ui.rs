//! As telas: entrada, sala (sem sidebar fixa — grafo vivo com menu radial e palco
//! adaptativo com prioridade para tela + tira de câmeras) e janelas soltas (detach).

use std::sync::LazyLock;
use std::time::Instant;

use iced::widget::{
    button, canvas, center, column, container, hover, image, mouse_area, opaque, responsive, row,
    scrollable, shader, slider, space, stack, svg, text, text_input, tooltip, Id,
};
use iced::{window, Alignment, Color, Element, Fill, Padding, Size};

use crate::config::{Conteudo, Qualidade, QUALIDADES_FIXAS};
use crate::enfeites::{self, Faixa, Varredura, Vu};
use crate::grafo::{self, EstadoRadial, Grafo};
use crate::logo::{Logo, LogoCanvas};
use crate::motor::{self, AlvoTela, Fonte, OpcaoTela, VistaPropria};
use crate::sala::{self, AlvoTile, Conexao, EstadoEu, EstadoTile, JanelaSolta, Sala, Tile};
use crate::{icones, movimento, particulas, tema, video, App, Entrada, Message, Tela};

pub const ID_NOME: &str = "editar-nome";

const LOGO_ENTRADA_PNG: &[u8] = include_bytes!("../../../assets/logo-entrada.png");

static LOGO_ENTRADA: LazyLock<Option<image::Handle>> = LazyLock::new(|| {
    let d = png::Decoder::new(std::io::Cursor::new(LOGO_ENTRADA_PNG));
    let mut leitor = d.read_info().ok()?;
    let mut buf = vec![0; leitor.output_buffer_size()?];
    let info = leitor.next_frame(&mut buf).ok()?;
    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
        return None;
    }
    buf.truncate(info.buffer_size());
    Some(image::Handle::from_rgba(info.width, info.height, buf))
});

type El<'a> = Element<'a, Message>;

pub fn view(app: &App, id: window::Id) -> El<'_> {
    if id != app.janela {
        return view_janela_solta(app, id);
    }
    let cheia = matches!(&app.tela, Tela::Sala(s) if s.cheia.is_some());
    let corpo: El = match &app.tela {
        Tela::Entrada(e) => entrada(app, e),
        Tela::Sala(s) => tela_sala(app, s),
    };
    let envolvido = container(corpo)
        .width(Fill)
        .height(Fill)
        .style(if cheia {
            tema::fundo_ceu
        } else {
            tema::moldura_janela
        })
        .into();
    envolver_redimensionamento(app.janela, envolvido, cheia)
}

/// Conteúdo de uma janela destacada (pop-out) de live ou câmera.
fn view_janela_solta<'a>(app: &'a App, wid: window::Id) -> El<'a> {
    let Tela::Sala(s) = &app.tela else {
        return container(space())
            .width(Fill)
            .height(Fill)
            .style(tema::palco)
            .into();
    };
    let Some(&j) = s.soltas.get(&wid) else {
        return container(space())
            .width(Fill)
            .height(Fill)
            .style(tema::palco)
            .into();
    };
    let (titulo_solta, cor_ponto): (String, Color) = match j.alvo {
        AlvoTile::Remoto(emissor) => {
            let cor = tema::cor_de(&s.dono(emissor).to_string());
            let nome = s
                .no_ar
                .get(&emissor)
                .map(|x| x.nome.as_str())
                .unwrap_or("Transmissão");
            (format!("Bifröst · {nome}"), cor)
        }
        AlvoTile::Propria(Fonte::Tela) => ("Bifröst · Sua tela".into(), tema::FOCO),
        AlvoTile::Propria(Fonte::Camera) => ("Bifröst · Sua câmera".into(), tema::CORES[4]),
    };
    let video_corpo: El = match j.alvo {
        AlvoTile::Remoto(emissor) => match s.tiles.iter().find(|t| t.emissor == emissor) {
            Some(t) => tile_remoto(app, s, t, ModoTile::Solta(wid, j)),
            None => container(text("Transmissão encerrada.").size(14).color(tema::APAGADO))
                .center(Fill)
                .into(),
        },
        AlvoTile::Propria(fonte) => match s.motor.vista_propria(fonte) {
            Some(v) => tile_proprio(app, s, fonte, v, ModoTile::Solta(wid, j)),
            None => container(text("Prévia desligada.").size(14).color(tema::APAGADO))
                .center(Fill)
                .into(),
        },
    };
    let transparente = cfg!(not(windows)) && j.opacidade < 0.99;
    let alfa_barra = j.opacidade.max(0.45);
    let corpo: El = if !j.moldura_limpa && !j.cheia {
        let info = row![
            logo_canvas(app, 22.0, 14.0, s.eu.no_ar(), s.ar_mudou),
            container(space().width(6).height(6)).style(move |_: &iced::Theme| container::Style {
                background: Some(cor_ponto.into()),
                border: iced::border::rounded(999),
                ..Default::default()
            }),
            text(titulo_solta)
                .size(12.5)
                .font(tema::FONTE_600)
                .color(tema::GEADA)
                .wrapping(text::Wrapping::None),
        ]
        .spacing(7)
        .align_y(Alignment::Center);

        let arraste = mouse_area(
            container(info)
                .width(Fill)
                .height(Fill)
                .align_y(Alignment::Center)
                .clip(true),
        )
        .on_press(Message::ArrastarJanela(wid))
        .on_double_click(Message::MaximizarJanela(wid));

        let barra_solta = container(
            row![arraste, controles_janela(wid)]
                .spacing(6)
                .align_y(Alignment::Center),
        )
        .padding(Padding {
            top: 0.0,
            right: 6.0,
            bottom: 0.0,
            left: 10.0,
        })
        .height(34)
        .center_y(34)
        .style(move |t: &iced::Theme| {
            if transparente {
                container::Style {
                    background: Some(tema::alfa(tema::CEU, alfa_barra).into()),
                    text_color: Some(tema::GEADA),
                    ..Default::default()
                }
            } else {
                tema::cabecalho(t)
            }
        });

        column![
            barra_solta,
            faixa(app, s),
            container(video_corpo).width(Fill).height(Fill),
        ]
        .width(Fill)
        .height(Fill)
        .into()
    } else {
        video_corpo
    };
    let estilo = if transparente {
        |_: &iced::Theme| container::Style {
            background: Some(Color::TRANSPARENT.into()),
            ..Default::default()
        }
    } else if j.cheia {
        tema::palco
    } else {
        tema::moldura_janela
    };
    let janela = container(corpo)
        .width(Fill)
        .height(Fill)
        .style(estilo)
        .into();
    envolver_redimensionamento(wid, janela, j.cheia)
}

/// Zonas finas invisíveis (5 px) nas 8 bordas/cantos para redimensionar janelas sem barra do SO.
fn envolver_redimensionamento<'a>(wid: window::Id, conteudo: El<'a>, tela_cheia: bool) -> El<'a> {
    if tela_cheia {
        return conteudo;
    }
    use iced::mouse::Interaction;
    use window::Direction;
    let b = 5.0;
    let canto = |dir: Direction, cursor: Interaction| -> El<'static> {
        mouse_area(space().width(b).height(b))
            .interaction(cursor)
            .on_press(Message::RedimensionarJanela(wid, dir))
            .into()
    };
    let horiz = |dir: Direction| -> El<'static> {
        mouse_area(space().width(Fill).height(b))
            .interaction(Interaction::ResizingVertically)
            .on_press(Message::RedimensionarJanela(wid, dir))
            .into()
    };
    let vert = |dir: Direction| -> El<'static> {
        mouse_area(space().width(b).height(Fill))
            .interaction(Interaction::ResizingHorizontally)
            .on_press(Message::RedimensionarJanela(wid, dir))
            .into()
    };

    let moldura = column![
        row![
            canto(Direction::NorthWest, Interaction::ResizingDiagonallyDown),
            horiz(Direction::North),
            canto(Direction::NorthEast, Interaction::ResizingDiagonallyUp),
        ]
        .height(b),
        row![
            vert(Direction::West),
            space().width(Fill).height(Fill),
            vert(Direction::East),
        ]
        .height(Fill),
        row![
            canto(Direction::SouthWest, Interaction::ResizingDiagonallyUp),
            horiz(Direction::South),
            canto(Direction::SouthEast, Interaction::ResizingDiagonallyDown),
        ]
        .height(b),
    ]
    .width(Fill)
    .height(Fill);

    stack![conteudo, moldura].into()
}

/// Controles minimalistas da barra de título integrada (Minimizar, Maximizar, Fechar).
fn controles_janela(wid: window::Id) -> El<'static> {
    let btn = |h: &svg::Handle, dica: &'static str, perigo: bool, msg: Message| -> El<'static> {
        let cor = if perigo { tema::GEADA } else { tema::APAGADO };
        let b = button(icone(h, 13.5, cor))
            .padding([6, 8])
            .style(tema::botao_janela(perigo))
            .on_press(msg);
        tooltip(
            b,
            container(text(dica).size(11.5))
                .padding([3, 7])
                .style(tema::dica),
            tooltip::Position::Bottom,
        )
        .gap(5)
        .into()
    };
    row![
        btn(
            &icones::MINIMIZAR,
            "Minimizar",
            false,
            Message::MinimizarJanela(wid),
        ),
        btn(
            &icones::MAXIMIZAR,
            "Maximizar / Restaurar",
            false,
            Message::MaximizarJanela(wid),
        ),
        btn(&icones::X, "Fechar", true, Message::FecharJanela(wid)),
    ]
    .spacing(2)
    .align_y(Alignment::Center)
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

fn botao_largo<'a>(
    h: &svg::Handle,
    t: &'a str,
    cor: Color,
    estilo: fn(&iced::Theme, button::Status) -> button::Style,
    msg: Option<Message>,
) -> El<'a> {
    button(
        row![icone(h, 16.0, cor), text(t).size(14).font(tema::FONTE_600)]
            .spacing(8)
            .align_y(Alignment::Center),
    )
    .width(Fill)
    .padding([9, 12])
    .style(estilo)
    .on_press_maybe(msg)
    .into()
}

fn botao_icone<'a>(h: &svg::Handle, dica: &'a str, ativo: bool, msg: Message) -> El<'a> {
    botao_icone_cor(h, dica, ativo, tema::FOCO, msg)
}

fn botao_icone_cor<'a>(
    h: &svg::Handle,
    dica: &'a str,
    ativo: bool,
    cor_ativo: Color,
    msg: Message,
) -> El<'a> {
    let b = button(icone(h, 15.5, if ativo { cor_ativo } else { tema::GEADA }))
        .padding(7)
        .style(tema::botao_icone_cor(ativo, cor_ativo))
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

fn pilula_acao<'a>(
    h: &svg::Handle,
    rotulo: &'a str,
    ativo: bool,
    cor_ativo: Color,
    msg: Option<Message>,
) -> El<'a> {
    let cor_ic = if ativo { cor_ativo } else { tema::GEADA };
    button(
        row![
            icone(h, 15.0, cor_ic),
            text(rotulo)
                .size(13)
                .font(tema::FONTE_600)
                .wrapping(text::Wrapping::None)
        ]
        .spacing(6)
        .align_y(Alignment::Center),
    )
    .padding([6, 12])
    .style(tema::pilula(ativo, cor_ativo))
    .on_press_maybe(msg)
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
    let logo_topo: El<'a> = match LOGO_ENTRADA.as_ref() {
        Some(h) => container(image(h.clone()).width(204).height(137))
            .center_x(Fill)
            .into(),
        None => container(logo_canvas(app, 200.0, 134.0, false, None))
            .center_x(Fill)
            .into(),
    };
    let mut form = column![
        logo_topo,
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

    if let Some(a) = &app.atualizacao {
        let rotulo_up = if app.atualizando {
            format!("Atualizando para v{}…", a.versao)
        } else if a.automatica() {
            format!("Atualizar para v{}", a.versao)
        } else {
            format!("Nova versão v{} disponível", a.versao)
        };
        form = form.push(
            button(
                row![
                    icone(&icones::BAIXAR, 15.0, tema::OK),
                    text(rotulo_up)
                        .size(13.5)
                        .font(tema::FONTE_600)
                        .color(tema::OK),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            )
            .width(Fill)
            .padding([9, 12])
            .style(tema::pilula(true, tema::OK))
            .on_press_maybe((!app.atualizando).then_some(Message::AtualizarApp)),
        );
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
        let qual = if u.convite_emissor.is_some() {
            "Sua última sala"
        } else {
            "Última sala"
        };
        form = form.push(
            row![
                text(qual).size(13.5).color(tema::APAGADO),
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
    form = form.push(
        text(format!("v{}", crate::atualizar::VERSAO_ATUAL))
            .size(11.5)
            .color(tema::APAGADO)
            .width(Fill)
            .align_x(Alignment::Center),
    );

    let cartao = container(form)
        .padding(Padding::from([26, 28]))
        .width(440)
        .style(tema::cartao_entrada);
    let barra_topo = row![
        mouse_area(space().width(Fill).height(38))
            .on_press(Message::ArrastarJanela(app.janela))
            .on_double_click(Message::MaximizarJanela(app.janela)),
        container(controles_janela(app.janela)).padding([4, 10]),
    ]
    .width(Fill)
    .align_y(Alignment::Center);

    stack![
        particulas_fundo(app, app.minimizada, false),
        column![
            barra_topo,
            container(
                scrollable(container(cartao).center_x(Fill).padding(20)).style(tema::rolagem)
            )
            .center(Fill),
        ]
        .width(Fill)
        .height(Fill),
    ]
    .into()
}

// ---------------------------------------------------------------- sala

fn tela_sala<'a>(app: &'a App, s: &'a Sala) -> El<'a> {
    if let Some(alvo) = s.cheia {
        let cheio: Option<El<'a>> = match alvo {
            AlvoTile::Remoto(e) => s
                .tiles
                .iter()
                .find(|t| t.emissor == e)
                .map(|t| tile_remoto(app, s, t, ModoTile::Cheia)),
            AlvoTile::Propria(f) => s
                .motor
                .vista_propria(f)
                .map(|v| tile_proprio(app, s, f, v, ModoTile::Cheia)),
        };
        if let Some(el) = cheio {
            return container(el)
                .width(Fill)
                .height(Fill)
                .style(tema::palco)
                .into();
        }
    }

    // Posição fixa do aviso para o iced não recriar o palco/grafo quando um aviso aparece.
    let aviso: El = match &app.aviso {
        Some((t, _)) => container(
            button(text(t).size(13.5).color(tema::ALERTA))
                .padding([7, 14])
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

    // Palco ocupa 100% da largura (sem sidebar fixa); ajustes abrem como painel flutuante.
    let mut camadas = stack![palco(app, s)];
    if s.ajustes_abertos {
        let painel = container(
            row![
                space::horizontal(),
                container(painel_ajustes(app, s))
                    .width(330)
                    .height(Fill)
                    .padding(Padding {
                        top: 10.0,
                        right: 12.0,
                        bottom: 12.0,
                        left: 0.0,
                    }),
            ]
            .height(Fill),
        )
        .width(Fill)
        .height(Fill);
        camadas = camadas.push(painel);
    }

    let sala = column![
        cabecalho(app, s),
        faixa(app, s),
        aviso,
        container(camadas).width(Fill).height(Fill),
    ];
    // Sempre um `stack!`: assim abrir o seletor não recria o palco e o grafo.
    stack![sala]
        .push(s.telas.as_deref().map(seletor_de_telas))
        .into()
}

fn medidas_texto(s: &Sala) -> (String, Color) {
    match &s.con {
        Conexao::Conectando(1) => ("conectando…".into(), tema::APAGADO),
        Conexao::Conectando(n) => (format!("reconectando… (tentativa {n})"), tema::ALERTA),
        Conexao::NaSala => (
            match s.gente().len() {
                0 | 1 => "só você na sala".into(),
                n => format!("{n} na sala"),
            },
            tema::APAGADO,
        ),
        Conexao::Caiu(_) => ("sem conexão, tentando de novo…".into(), tema::ALERTA),
        Conexao::Recusado(m) => (m.clone(), tema::ERRO),
    }
}

/// Chip compacto de telemetria no cabeçalho (AO VIVO, resolução/bitrate, espectadores, rota).
fn chip_topo<'a>(texto: String, cor_texto: Color, destaque: Option<Color>) -> El<'a> {
    let mut r = row![].spacing(5).align_y(Alignment::Center);
    if let Some(c) = destaque {
        r = r.push(
            container(space().width(6).height(6)).style(move |_: &iced::Theme| container::Style {
                background: Some(c.into()),
                border: iced::border::rounded(999),
                ..Default::default()
            }),
        );
    }
    r = r.push(
        text(texto)
            .size(11.5)
            .font(tema::FONTE_600)
            .color(cor_texto)
            .wrapping(text::Wrapping::None),
    );
    let fundo = destaque
        .map(|c| tema::alfa(c, 0.14))
        .unwrap_or_else(|| tema::alfa(tema::SUP, 0.85));
    let borda = destaque
        .map(|c| tema::alfa(c, 0.42))
        .unwrap_or_else(|| tema::alfa(tema::LINHA, 0.9));
    container(r)
        .padding([3, 8])
        .style(move |_: &iced::Theme| container::Style {
            background: Some(fundo.into()),
            border: iced::border::rounded(999).color(borda).width(1.0),
            ..Default::default()
        })
        .into()
}

fn cabecalho<'a>(app: &'a App, s: &'a Sala) -> El<'a> {
    let tem_videos = s.tem_tiles_no_palco();
    let copiado = s
        .link_copiado
        .is_some_and(|t| movimento::decorrido(t, app.agora) < 2.0);

    let mut info = row![
        logo_canvas(app, 32.0, 21.0, s.eu.no_ar(), s.ar_mudou),
        text("Bifröst").size(16.0).font(tema::FONTE_700),
    ]
    .spacing(9)
    .align_y(Alignment::Center);

    if s.eu.no_ar() {
        info = info.push(chip_topo("AO VIVO".into(), tema::ERRO, Some(tema::ERRO)));
        if s.eu.tela.no_ar() {
            let m = &s.eu.tela.medidas;
            let res = match m.resolucao.filter(|(w, h)| *w > 0 && *h > 0) {
                Some((w, h)) => format!("{w}×{h} · {:.1} Mbps", m.kbps as f32 / 1000.0),
                None => format!("Tela · {:.1} Mbps", m.kbps as f32 / 1000.0),
            };
            info = info.push(chip_topo(res, tema::FOCO, Some(tema::FOCO)));
        }
        if s.eu.camera.no_ar() {
            let txt = if s.eu.tela.no_ar() {
                "Câmera".into()
            } else {
                format!("Câmera · {:.1} Mbps", s.eu.camera.medidas.kbps as f32 / 1000.0)
            };
            info = info.push(chip_topo(txt, tema::CORES[4], Some(tema::CORES[4])));
        }
        let assistindo = s.eu.tela.medidas.assistindo + s.eu.camera.medidas.assistindo;
        let cor_v = if assistindo > 0 { tema::OK } else { tema::APAGADO };
        info = info.push(chip_topo(
            if assistindo == 1 {
                "1 assistindo".into()
            } else {
                format!("{assistindo} assistindo")
            },
            cor_v,
            (assistindo > 0).then_some(tema::OK),
        ));
        let via = s
            .eu
            .tela
            .medidas
            .via
            .as_deref()
            .or(s.eu.camera.medidas.via.as_deref());
        if let Some(v) = via {
            info = info.push(chip_topo(v.to_string(), tema::MEDIDAS, None));
        }
        let prob = s
            .eu
            .tela
            .medidas
            .problema
            .as_deref()
            .or(s.eu.camera.medidas.problema.as_deref());
        if let Some(p) = prob {
            info = info.push(chip_topo(p.to_string(), tema::ALERTA, Some(tema::ALERTA)));
        }
    } else {
        let (med, cor) = medidas_texto(s);
        let ponto = match &s.con {
            Conexao::NaSala => Some(tema::OK),
            Conexao::Conectando(_) | Conexao::Caiu(_) => Some(tema::ALERTA),
            Conexao::Recusado(_) => Some(tema::ERRO),
        };
        info = info.push(chip_topo(med, cor, ponto));
    }

    // Área esquerda arrastável (funciona como barra de título nativa, sem barra cinza do SO)
    let area_arraste = mouse_area(
        container(info)
            .width(Fill)
            .height(Fill)
            .align_y(Alignment::Center)
            .clip(true),
    )
    .on_press(Message::ArrastarJanela(app.janela))
    .on_double_click(Message::MaximizarJanela(app.janela));

    let mut barra = row![area_arraste].spacing(8).align_y(Alignment::Center);

    if let Some(a) = &app.atualizacao {
        let rotulo_up = if app.atualizando {
            "Atualizando…".to_string()
        } else if a.automatica() {
            format!("v{} · Atualizar", a.versao)
        } else {
            format!("v{} disponível", a.versao)
        };
        barra = barra.push(
            button(
                row![
                    icone(&icones::BAIXAR, 14.0, tema::OK),
                    text(rotulo_up)
                        .size(12.5)
                        .font(tema::FONTE_600)
                        .color(tema::OK)
                        .wrapping(text::Wrapping::None),
                ]
                .spacing(5)
                .align_y(Alignment::Center),
            )
            .padding([5, 10])
            .style(tema::pilula(true, tema::OK))
            .on_press_maybe((!app.atualizando).then_some(Message::AtualizarApp)),
        );
    }

    if tem_videos {
        barra = barra.push(pilula_acao(
            if s.ver_grafo {
                &icones::GRADE
            } else {
                &icones::GRAFO
            },
            if s.ver_grafo {
                "Voltar às telas"
            } else {
                "Grafo"
            },
            s.ver_grafo,
            tema::FOCO,
            Some(Message::AlternarVerGrafo),
        ));
    }

    barra = barra
        .push(pilula_acao(
            if copiado {
                &icones::CHECK
            } else {
                &icones::ELO
            },
            if copiado { "Copiado" } else { "Convidar" },
            copiado,
            tema::OK,
            Some(Message::Convidar),
        ))
        .push(botao_icone(
            &icones::AJUSTES,
            "Ajustes, som e participantes",
            s.ajustes_abertos,
            Message::AlternarAjustes,
        ))
        .push(container(space().width(1).height(18)).style(tema::linha))
        .push(controles_janela(app.janela));

    container(barra)
        .padding(Padding {
            top: 0.0,
            right: 10.0,
            bottom: 0.0,
            left: 14.0,
        })
        .height(46)
        .center_y(46)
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
    canvas(Faixa {
        progresso: p,
        vu: s.eu.vu,
        pausado: app.minimizada,
        reduzir: app.reduzir,
    })
    .width(Fill)
    .height(2)
    .into()
}

// ---------------------------------------------------------------- painel flutuante de ajustes

fn painel_ajustes<'a>(app: &'a App, s: &'a Sala) -> El<'a> {
    let tx = &app.cfg.transmissao;
    let pode = s.pode_transmitir() && s.con == Conexao::NaSala;
    let no_ar_tela = s.eu.tela.no_ar();
    let no_ar_cam = s.eu.camera.no_ar();

    let topo = row![
        text("Ajustes da sala").size(15).font(tema::FONTE_600),
        space::horizontal(),
        botao_icone(&icones::X, "Fechar", false, Message::AlternarAjustes),
    ]
    .align_y(Alignment::Center);

    // 1. Transmissão (Tela + Câmera independentes)
    let mut secao_tx = column![rotulo("Sua transmissão")].spacing(8);

    let btn_tela = match &s.eu.tela.estado {
        EstadoEu::NoAr => botao_largo(
            &icones::PARAR,
            "Parar de compartilhar tela",
            tema::ERRO,
            tema::botao_parar,
            Some(Message::PararCompartilhar(Fonte::Tela)),
        ),
        EstadoEu::Parando => botao_largo(
            &icones::PARAR,
            "Parando tela…",
            tema::ERRO,
            tema::botao_parar,
            None,
        ),
        EstadoEu::Abrindo(t) => botao_largo(
            &icones::PARAR,
            t,
            tema::ERRO,
            tema::botao_parar,
            Some(Message::PararCompartilhar(Fonte::Tela)),
        ),
        EstadoEu::Fora => botao_largo(
            &icones::TELA,
            "Compartilhar tela",
            tema::CHAO,
            tema::botao_principal,
            (pode && motor::RECURSOS.transmitir.is_ok())
                .then_some(Message::Compartilhar(Fonte::Tela)),
        ),
    };
    let btn_cam = match &s.eu.camera.estado {
        EstadoEu::NoAr => botao_largo(
            &icones::PARAR,
            "Fechar câmera",
            tema::ERRO,
            tema::botao_parar,
            Some(Message::PararCompartilhar(Fonte::Camera)),
        ),
        EstadoEu::Parando => botao_largo(
            &icones::PARAR,
            "Fechando câmera…",
            tema::ERRO,
            tema::botao_parar,
            None,
        ),
        EstadoEu::Abrindo(t) => botao_largo(
            &icones::PARAR,
            t,
            tema::ERRO,
            tema::botao_parar,
            Some(Message::PararCompartilhar(Fonte::Camera)),
        ),
        EstadoEu::Fora => botao_largo(
            &icones::CAM,
            "Abrir câmera",
            tema::GEADA,
            tema::botao,
            (pode && motor::RECURSOS.camera.is_ok())
                .then_some(Message::Compartilhar(Fonte::Camera)),
        ),
    };
    secao_tx = secao_tx.push(btn_tela);
    if no_ar_tela {
        secao_tx = secao_tx.push(botao_largo(
            &icones::TROCAR,
            "Trocar tela / janela",
            tema::FOCO,
            tema::botao,
            Some(Message::TrocarTela),
        ));
    }
    secao_tx = secao_tx.push(btn_cam);

    // Prévia própria (só para você): olho aberto/fechado + Tela / Câmera
    if no_ar_tela || no_ar_cam {
        let mut prev = row![].spacing(6);
        if no_ar_tela {
            let vendo = s.motor.vista_propria(Fonte::Tela).is_some();
            prev = prev.push(pilula_acao(
                if vendo {
                    &icones::OLHO
                } else {
                    &icones::OLHO_FECHADO
                },
                "Tela",
                vendo,
                tema::FOCO,
                Some(Message::VerPropria(Fonte::Tela, !vendo)),
            ));
        }
        if no_ar_cam {
            let vendo = s.motor.vista_propria(Fonte::Camera).is_some();
            prev = prev.push(pilula_acao(
                if vendo {
                    &icones::OLHO
                } else {
                    &icones::OLHO_FECHADO
                },
                "Câmera",
                vendo,
                tema::CORES[4],
                Some(Message::VerPropria(Fonte::Camera, !vendo)),
            ));
        }
        secao_tx = secao_tx.push(prev);
    }

    if let Some(e) = s.eu.ultimo_erro() {
        secao_tx = secao_tx.push(caixa_aviso(e, true));
    }
    if let Err(m) = motor::RECURSOS.transmitir {
        secao_tx = secao_tx.push(text(m).size(12).color(tema::APAGADO));
    } else if !s.pode_transmitir() {
        secao_tx = secao_tx.push(
            text("Este convite só deixa assistir.")
                .size(12)
                .color(tema::APAGADO),
        );
    }

    // 2. Som da tela
    let descricao_som = if motor::RECURSOS.som_por_programa.is_ok() {
        s.eu.som.as_str()
    } else {
        "Indisponível aqui"
    };
    let mut secao_som = column![
        rotulo("Som da tela"),
        row![
            button(
                row![
                    text(descricao_som)
                        .size(13.5)
                        .color(tema::GEADA)
                        .width(Fill),
                    chevron(s.programas_abertos),
                ]
                .spacing(6)
                .align_y(Alignment::Center)
            )
            .padding([5, 8])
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
    ]
    .spacing(6);
    if no_ar_tela {
        secao_som = secao_som.push(
            canvas(Vu {
                nivel: s.eu.vu,
                mudo: tx.silenciado,
            })
            .width(Fill)
            .height(5),
        );
    }
    if s.programas_abertos {
        secao_som = secao_som.push(programas(app, s));
    }

    // 3. Conteúdo e qualidade
    let opcao = |t: &'static str, c: Conteudo| {
        button(
            text(t)
                .size(12.5)
                .font(tema::FONTE_500)
                .width(Fill)
                .align_x(Alignment::Center),
        )
        .width(Fill)
        .padding([6, 6])
        .style(tema::botao_opcao(tx.conteudo == c))
        .on_press(Message::Conteudo(c))
    };
    let mut secao_qual = column![
        rotulo("Conteúdo"),
        row![
            opcao("Jogo ou vídeo", Conteudo::Jogo),
            opcao("Texto ou código", Conteudo::Texto)
        ]
        .spacing(6),
        rotulo("Qualidade"),
        button(
            row![
                text(tx.qualidade.rotulo()).size(13).width(Fill),
                chevron(s.qualidades_abertas)
            ]
            .align_y(Alignment::Center)
        )
        .width(Fill)
        .padding([7, 10])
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
        for op in todas {
            let marcada = op == tx.qualidade;
            lista = lista.push(
                button(
                    row![
                        text(op.rotulo()).size(13).width(Fill),
                        if marcada {
                            icone(&icones::CHECK, 14.0, tema::FOCO)
                        } else {
                            space().width(14).into()
                        }
                    ]
                    .align_y(Alignment::Center),
                )
                .width(Fill)
                .padding([5, 8])
                .style(tema::botao_linha(marcada))
                .on_press(Message::Qualidade(op)),
            );
        }
        secao_qual = secao_qual.push(container(lista).padding(4).style(tema::cartao));
    }

    // 4. Ao vivo + Na sala
    let secao_vivo = ao_vivo_compacto(s);
    let secao_gente = na_sala_compacto(app, s);

    let p_varredura = enfeites::quanto(
        s.ar_mudou,
        s.eu.no_ar(),
        app.agora,
        0.8,
        app.reduzir,
        movimento::sai,
    );
    let cartao_tx: El = stack![
        container(secao_tx)
            .padding(12)
            .width(Fill)
            .style(tema::cartao),
        canvas(Varredura {
            progresso: p_varredura
        })
        .width(Fill)
        .height(Fill),
    ]
    .into();

    let corpo = column![
        topo,
        container(space::horizontal())
            .height(1)
            .width(Fill)
            .style(tema::linha),
        cartao_tx,
        secao_som,
        secao_qual,
        secao_vivo,
        secao_gente,
    ]
    .spacing(16)
    .padding(16);

    container(scrollable(corpo).height(Fill).style(tema::rolagem))
        .width(Fill)
        .height(Fill)
        .style(tema::painel_flutuante)
        .into()
}

/// A janela "Compartilhar tela": monitores e janelas, com miniatura.
fn seletor_de_telas(opcoes: &[OpcaoTela]) -> El<'_> {
    let (monitores, janelas): (Vec<_>, Vec<_>) = opcoes
        .iter()
        .partition(|o| matches!(o.alvo, AlvoTela::Monitor(_)));
    let mut corpo = column![secao_de_telas("Telas", monitores)].spacing(16);
    if !janelas.is_empty() {
        corpo = corpo.push(secao_de_telas("Janelas", janelas));
    }
    let painel = container(
        column![
            row![
                text("Compartilhar tela").size(17).font(tema::FONTE_700),
                space::horizontal(),
                botao_icone(&icones::X, "Fechar (Esc)", false, Message::FecharTelas),
            ]
            .align_y(Alignment::Center),
            scrollable(container(corpo).padding(Padding::ZERO.right(12))).style(tema::rolagem),
        ]
        .spacing(12),
    )
    .padding(18)
    .max_width(800)
    .style(tema::painel_flutuante);
    // Clicar fora fecha; dentro, não.
    opaque(
        mouse_area(center(opaque(painel)).padding(20).style(tema::veu))
            .on_press(Message::FecharTelas),
    )
}

fn secao_de_telas<'a>(titulo: &'a str, v: Vec<&'a OpcaoTela>) -> El<'a> {
    column![
        rotulo(titulo),
        iced::widget::Grid::with_children(v.into_iter().map(cartao_de_tela))
            .fluid(250)
            .spacing(10)
            .height(iced::widget::grid::aspect_ratio(230, 182)),
    ]
    .spacing(8)
    .into()
}

fn cartao_de_tela(o: &OpcaoTela) -> El<'_> {
    let monitor = matches!(o.alvo, AlvoTela::Monitor(_));
    let foto: El = match &o.miniatura {
        Some(h) => image(h.clone()).width(Fill).height(Fill).into(),
        None => icone(
            if monitor {
                &icones::TELA
            } else {
                &icones::SOLTAR
            },
            26.0,
            tema::BORDA_HOVER,
        ),
    };
    let cor = if o.minimizada {
        tema::APAGADO
    } else {
        tema::GEADA
    };
    button(
        column![
            container(foto)
                .center(Fill)
                .clip(true)
                .style(tema::fundo_miniatura),
            column![
                text(o.rotulo.as_str())
                    .size(13)
                    .font(tema::FONTE_600)
                    .color(cor)
                    .wrapping(text::Wrapping::None),
                text(o.detalhe.as_str())
                    .size(11.5)
                    .color(tema::APAGADO)
                    .wrapping(text::Wrapping::None),
            ]
            .width(Fill)
            .clip(true),
        ]
        .spacing(7),
    )
    .width(Fill)
    .height(Fill)
    .padding(8)
    .style(tema::botao_cartao)
    .on_press_maybe((!o.minimizada).then(|| Message::EscolherTela(o.alvo.clone())))
    .into()
}

fn programas<'a>(app: &'a App, s: &'a Sala) -> El<'a> {
    let escolhidos = &app.cfg.transmissao.programas;
    let mut l = column![].spacing(2);
    let marca = |marcado: bool| -> El<'static> {
        container(if marcado {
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
        })
        .into()
    };
    l = l.push(
        button(
            row![
                marca(escolhidos.is_empty()),
                text("Todos, menos o Discord").size(13)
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
                    .size(12)
                    .color(tema::APAGADO),
            );
        }
        Some(Err(e)) => l = l.push(text(e.as_str()).size(12).color(tema::ALERTA)),
        Some(Ok(v)) if v.is_empty() && escolhidos.is_empty() => {
            l = l.push(
                text("Nenhum programa tocando som agora.")
                    .size(12)
                    .color(tema::APAGADO),
            );
        }
        Some(Ok(v)) => {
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
                let mut nomes = column![text(nome).size(13)];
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

fn ao_vivo_compacto<'a>(s: &'a Sala) -> El<'a> {
    let outras: Vec<_> = s.outras().collect();
    let mut c = column![rotulo(format!("Ao vivo ({})", outras.len()))].spacing(6);
    if outras.is_empty() {
        c = c.push(
            text("Nenhuma outra transmissão.")
                .size(13)
                .color(tema::APAGADO),
        );
        return c.into();
    }
    for (emissor, t) in outras {
        let cor = tema::cor_de(&s.dono(*emissor).to_string());
        let vendo = s.assistindo(*emissor);
        let tipo = if t.camera { "câmera" } else { "tela" };
        let detalhe = match (t.altura, vendo) {
            (Some(h), true) => format!("{tipo} · {h}p · assistindo"),
            (None, true) => format!("{tipo} · assistindo"),
            (Some(h), false) => format!("{tipo} · {h}p"),
            (None, false) => format!("{tipo} · assistir"),
        };
        let linha = row![
            icone(
                if t.camera {
                    &icones::CAM
                } else {
                    &icones::TELA
                },
                15.0,
                cor
            ),
            column![
                text(t.nome.as_str()).size(13.5).font(tema::FONTE_500),
                text(detalhe).size(11.5).color(tema::APAGADO),
            ]
            .width(Fill),
            icone(
                if vendo { &icones::X } else { &icones::OLHO },
                14.0,
                tema::APAGADO
            ),
        ]
        .spacing(9)
        .align_y(Alignment::Center);
        c = c.push(
            button(linha)
                .width(Fill)
                .padding([6, 8])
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

fn na_sala_compacto<'a>(app: &'a App, s: &'a Sala) -> El<'a> {
    let gente = s.gente();
    let mut c = column![rotulo(format!("Na sala ({})", gente.len()))].spacing(6);
    for (id, p) in gente {
        let voce = Some(id) == s.voce;
        let cor = tema::cor_de(&id.to_string());
        let mut linha = row![bola(&p.nome, cor, 26.0)]
            .spacing(8)
            .align_y(Alignment::Center);
        match (&s.editando_nome, voce) {
            (Some(n), true) => {
                linha = linha
                    .push(
                        text_input("Seu nome", n)
                            .id(Id::new(ID_NOME))
                            .on_input(Message::NomeEditado)
                            .on_submit(Message::SalvarNome)
                            .padding([4, 8])
                            .size(13.5)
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
                        .size(13.5)
                        .font(tema::FONTE_500)
                        .wrapping(text::Wrapping::None),
                );
                if voce {
                    linha = linha.push(
                        container(text("você").size(11).font(tema::FONTE_600))
                            .padding([1, 6])
                            .style(|_: &iced::Theme| container::Style {
                                background: Some(tema::SUP2.into()),
                                text_color: Some(tema::APAGADO),
                                border: iced::border::rounded(999),
                                ..Default::default()
                            }),
                    );
                }
                linha = linha.push(space::horizontal());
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
        c = c.push(container(linha).padding([3, 4]).width(Fill));
    }
    if s.pode_transmitir() {
        let copiado_emissor = s
            .link_emissor_copiado
            .is_some_and(|t| movimento::decorrido(t, app.agora) < 2.0);
        c = c.push(
            button(
                row![
                    icone(
                        if copiado_emissor {
                            &icones::CHECK
                        } else {
                            &icones::TELA
                        },
                        15.0,
                        if copiado_emissor {
                            tema::OK
                        } else {
                            tema::FOCO
                        },
                    ),
                    text(if copiado_emissor {
                        "Link de co-transmissão copiado"
                    } else {
                        "Convidar para transmitir"
                    })
                    .size(13.5)
                    .font(tema::FONTE_600),
                ]
                .spacing(7)
                .align_y(Alignment::Center),
            )
            .width(Fill)
            .padding([8, 10])
            .style(tema::pilula(
                copiado_emissor,
                if copiado_emissor { tema::OK } else { tema::FOCO },
            ))
            .on_press(Message::ConvidarEmissor),
        );
    }
    c = c.push(
        button(
            row![
                icone(&icones::PORTA, 15.0, tema::GEADA),
                text("Trocar sala").size(13.5).font(tema::FONTE_600)
            ]
            .spacing(7)
            .align_y(Alignment::Center),
        )
        .width(Fill)
        .padding([8, 10])
        .style(tema::botao)
        .on_press(Message::TrocarSala),
    );
    c.into()
}

// ---------------------------------------------------------------- palco

pub fn mensagem_do_palco(s: &Sala) -> (String, &'static str) {
    match s.outras().count() {
        0 if s.eu.no_ar() => (
            "Você está no ar".into(),
            "Clique no seu nó para ações, ou nos satélites para ver sua prévia.",
        ),
        0 => (
            "A ponte está vazia".into(),
            "Clique no seu nó para compartilhar tela ou abrir a câmera.",
        ),
        n => (
            if n == 1 {
                "Uma transmissão no ar".into()
            } else {
                format!("{n} transmissões no ar")
            },
            "Clique num satélite para assistir, ou no seu nó para transmitir.",
        ),
    }
}

pub fn titulo_do_palco(s: &Sala) -> String {
    mensagem_do_palco(s).0
}

fn palco<'a>(app: &'a App, s: &'a Sala) -> El<'a> {
    let mostrar_grafo = s.ver_grafo || !s.tem_tiles_no_palco();
    if mostrar_grafo {
        return palco_grafo(app, s);
    }

    let area_video: El = responsive(move |tamanho: Size| layout_adaptativo(app, s, tamanho)).into();
    let dock = dock_inferior(app, s);

    let base = container(
        column![
            container(area_video).padding(10).width(Fill).height(Fill),
            container(dock)
                .padding(Padding {
                    top: 0.0,
                    right: 12.0,
                    bottom: 10.0,
                    left: 12.0,
                })
                .center_x(Fill),
        ]
        .height(Fill),
    )
    .width(Fill)
    .height(Fill)
    .style(tema::palco);

    if s.dimmer_som_aberto && s.eu.tela.no_ar() {
        let tx = &app.cfg.transmissao;
        let pct = if tx.silenciado {
            "Mudo".to_string()
        } else {
            format!("{}%", (tx.volume * 100.0).round() as u32)
        };
        let cor_pct = if tx.silenciado {
            tema::ERRO
        } else if tx.volume > 1.05 {
            tema::ALERTA
        } else {
            tema::GEADA
        };
        let dimmer = container(
            column![
                row![
                    botao_icone(
                        if tx.silenciado {
                            &icones::MUDO
                        } else {
                            &icones::SOM
                        },
                        if tx.silenciado {
                            "Ativar som da tela"
                        } else {
                            "Silenciar som da tela"
                        },
                        tx.silenciado,
                        Message::Silenciar,
                    ),
                    text("Som da tela").size(12.5).font(tema::FONTE_600),
                    space::horizontal(),
                    text(pct)
                        .size(12.5)
                        .font(tema::FONTE_600)
                        .color(cor_pct),
                    botao_icone(
                        &icones::X,
                        "Fechar",
                        false,
                        Message::AlternarDimmerSom,
                    ),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
                canvas(enfeites::DimmerVolume {
                    valor: tx.volume,
                    mudo: tx.silenciado,
                    vu: s.eu.vu,
                    reduzir: app.reduzir,
                })
                .width(268)
                .height(34),
            ]
            .spacing(4),
        )
        .width(296)
        .padding([8, 12])
        .style(tema::painel_flutuante);

        let camada_dimmer = column![
            space::vertical(),
            container(dimmer)
                .padding(Padding {
                    top: 0.0,
                    right: 12.0,
                    bottom: 64.0,
                    left: 12.0,
                })
                .center_x(Fill),
        ]
        .width(Fill)
        .height(Fill);

        return stack![base, camada_dimmer].into();
    }

    base.into()
}

fn palco_grafo<'a>(app: &'a App, s: &'a Sala) -> El<'a> {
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
                    camera: t.camera,
                    altura: t.altura,
                    nasceu: t.desde,
                    sua: false,
                    assistindo: s.assistindo(e),
                    vendo: Vec::new(),
                    vu: s
                        .tiles
                        .iter()
                        .find(|tile| tile.emissor == e && !tile.mudo)
                        .map(|tile| tile.nivel)
                        .unwrap_or(0.0),
                })
                .collect();
            if voce {
                if s.eu.tela.no_ar() {
                    telas.push(grafo::Satelite {
                        emissor: s.eu.tela.meu_emissor.unwrap_or(u32::MAX - 1),
                        camera: false,
                        altura: s.eu.tela.medidas.resolucao.map(|(_, h)| h),
                        nasceu: s.eu.tela.desde.unwrap_or(app.agora),
                        sua: true,
                        assistindo: false,
                        vendo: s
                            .eu
                            .tela
                            .medidas
                            .quem
                            .iter()
                            .filter_map(|q| ids.iter().position(|i| i == q))
                            .collect(),
                        vu: if app.cfg.transmissao.silenciado {
                            0.0
                        } else {
                            s.eu.vu
                        },
                    });
                }
                if s.eu.camera.no_ar() {
                    telas.push(grafo::Satelite {
                        emissor: s.eu.camera.meu_emissor.unwrap_or(u32::MAX),
                        camera: true,
                        altura: s.eu.camera.medidas.resolucao.map(|(_, h)| h),
                        nasceu: s.eu.camera.desde.unwrap_or(app.agora),
                        sua: true,
                        assistindo: false,
                        vendo: s
                            .eu
                            .camera
                            .medidas
                            .quem
                            .iter()
                            .filter_map(|q| ids.iter().position(|i| i == q))
                            .collect(),
                        vu: 0.0,
                    });
                }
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

    let copiado = s
        .link_copiado
        .is_some_and(|t| movimento::decorrido(t, app.agora) < 2.0);
    let radial = EstadoRadial {
        pode_transmitir: s.pode_transmitir() && s.con == Conexao::NaSala,
        tela_ativa: s.eu.tela.no_ar(),
        tela_abrindo: matches!(s.eu.tela.estado, EstadoEu::Abrindo(_)),
        camera_ativa: s.eu.camera.no_ar(),
        camera_abrindo: matches!(s.eu.camera.estado, EstadoEu::Abrindo(_)),
        silenciado: app.cfg.transmissao.silenciado,
        vu: s.eu.vu,
        link_copiado: copiado,
        ajustes_abertos: s.ajustes_abertos,
    };
    let pausado = app.minimizada;
    let reacoes: Vec<grafo::ReacaoGrafo> = s
        .reacoes
        .iter()
        .map(|r| grafo::ReacaoGrafo {
            id: r.id,
            de: r.de,
            alvo: r.alvo,
            tipo: r.tipo,
            cor: r.cor,
        })
        .collect();
    let g = Grafo {
        nos,
        titulo,
        subtitulo: sub,
        mensagem_desde,
        radial,
        reduzir: app.reduzir,
        pausado,
        fps: if s.eu.no_ar() { 30.0 } else { 60.0 },
        reacoes,
        troca_tela: s.ultima_troca_tela,
    };

    let mut camadas = stack![
        particulas_fundo(app, pausado, s.eu.no_ar()),
        canvas(g).width(Fill).height(Fill),
    ];

    // Barra discreta de reações no canto inferior direito do grafo
    if s.con == Conexao::NaSala {
        let alvo_padrao = s
            .outras()
            .next()
            .map(|(e, _)| *e)
            .or(s.eu.tela.meu_emissor);
        let barra_reacoes = container(botoes_reacao(alvo_padrao))
            .padding([5, 8])
            .style(tema::barra_flutuante);
        camadas = camadas.push(
            column![
                space::vertical(),
                row![space::horizontal(), barra_reacoes].padding(14),
            ]
            .width(Fill)
            .height(Fill),
        );
    }

    // Faixa discreta embaixo só quando há algo abrindo ou janelas soltas ativas.
    let status_abrindo: Option<(Fonte, &'static str)> =
        match (&s.eu.tela.estado, &s.eu.camera.estado) {
            (EstadoEu::Abrindo(t), _) => Some((Fonte::Tela, *t)),
            (_, EstadoEu::Abrindo(t)) => Some((Fonte::Camera, *t)),
            _ => None,
        };
    if let Some((fonte, texto)) = status_abrindo {
        let barra = container(
            row![
                text(texto).size(13).color(tema::GEADA),
                pilula_acao(
                    &icones::PARAR,
                    "Cancelar",
                    true,
                    tema::ERRO,
                    Some(Message::PararCompartilhar(fonte)),
                ),
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        )
        .padding([7, 14])
        .style(tema::barra_flutuante);
        camadas = camadas.push(
            column![
                space::vertical(),
                container(barra).padding(16).center_x(Fill),
            ]
            .width(Fill)
            .height(Fill),
        );
    } else if !s.soltas.is_empty() {
        let n = s.soltas.len();
        let texto = if n == 1 {
            "1 janela destacada ativa".to_string()
        } else {
            format!("{n} janelas destacadas ativas")
        };
        let barra = container(
            row![
                icone(&icones::SOLTAR, 14.0, tema::FOCO),
                text(texto).size(12.5).color(tema::APAGADO),
            ]
            .spacing(7)
            .align_y(Alignment::Center),
        )
        .padding([6, 12])
        .style(tema::barra_flutuante);
        camadas = camadas.push(
            column![
                space::vertical(),
                container(barra).padding(14).center_x(Fill),
            ]
            .width(Fill)
            .height(Fill),
        );
    }

    container(camadas)
        .width(Fill)
        .height(Fill)
        .style(tema::palco)
        .into()
}

/// Botão principal de canal no ar dentro de uma ilha da dock (ponto vivo + ícone +
/// palavra inteira; no hover vira vermelho suave indicando encerrar ao clicar).
fn botao_canal_vivo<'a>(
    h: &svg::Handle,
    rotulo: &'a str,
    dica: &'a str,
    cor: Color,
    msg: Message,
) -> El<'a> {
    let ponto = container(space().width(6).height(6)).style(move |_: &iced::Theme| {
        container::Style {
            background: Some(cor.into()),
            border: iced::border::rounded(999),
            ..Default::default()
        }
    });
    let b = button(
        row![
            ponto,
            icone(h, 14.5, cor),
            text(rotulo)
                .size(12.5)
                .font(tema::FONTE_600)
                .wrapping(text::Wrapping::None),
        ]
        .spacing(6)
        .align_y(Alignment::Center),
    )
    .padding([6, 11])
    .style(tema::botao_canal_vivo(cor))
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

/// Barra inferior flutuante em ilhas coesas sobre aura viva com espectro e micro-partículas.
fn dock_inferior<'a>(app: &'a App, s: &'a Sala) -> El<'a> {
    let pode = s.pode_transmitir() && s.con == Conexao::NaSala;
    let tx = &app.cfg.transmissao;

    // Ilha 1: Tela (no ar → cápsula azul com controle de parar, olho, trocar e volume;
    // fora do ar → pílula limpa com o nome inteiro).
    let ilha_tela: El = if s.eu.tela.no_ar() {
        let vendo_tela = s.motor.vista_propria(Fonte::Tela).is_some();
        let som_cor = if tx.silenciado {
            tema::ERRO
        } else {
            tema::FOCO
        };
        container(
            row![
                botao_canal_vivo(
                    &icones::TELA,
                    "Tela",
                    "Transmitindo tela · clique para encerrar",
                    tema::FOCO,
                    Message::AlternarCompartilhar(Fonte::Tela),
                ),
                botao_icone_cor(
                    if vendo_tela {
                        &icones::OLHO
                    } else {
                        &icones::OLHO_FECHADO
                    },
                    if vendo_tela {
                        "Ocultar prévia da tela"
                    } else {
                        "Mostrar prévia da tela"
                    },
                    vendo_tela,
                    tema::FOCO,
                    Message::VerPropria(Fonte::Tela, !vendo_tela),
                ),
                botao_icone(
                    &icones::TROCAR,
                    "Trocar tela / janela sem derrubar a live",
                    false,
                    Message::TrocarTela,
                ),
                botao_icone_cor(
                    if tx.silenciado {
                        &icones::MUDO
                    } else {
                        &icones::SOM
                    },
                    if tx.silenciado {
                        "Som da tela (mudo) · ajustar volume"
                    } else {
                        "Ajustar volume da tela"
                    },
                    s.dimmer_som_aberto || tx.silenciado,
                    som_cor,
                    Message::AlternarDimmerSom,
                ),
            ]
            .spacing(3)
            .align_y(Alignment::Center),
        )
        .padding([3, 4])
        .style(tema::ilha_dock(Some(tema::FOCO)))
        .into()
    } else {
        pilula_acao(
            &icones::TELA,
            if matches!(s.eu.tela.estado, EstadoEu::Abrindo(_)) {
                "Abrindo tela…"
            } else {
                "Tela"
            },
            s.eu.tela.ativo(),
            tema::ALERTA,
            (pode || s.eu.tela.ativo()).then_some(Message::AlternarCompartilhar(Fonte::Tela)),
        )
    };

    // Ilha 2: Câmera (no ar → cápsula violeta com "Câmera" inteiro + olho; fora do ar → "Câmera").
    let cor_cam = tema::CORES[4];
    let ilha_cam: El = if s.eu.camera.no_ar() {
        let vendo_cam = s.motor.vista_propria(Fonte::Camera).is_some();
        container(
            row![
                botao_canal_vivo(
                    &icones::CAM,
                    "Câmera",
                    "Câmera ativa · clique para fechar",
                    cor_cam,
                    Message::AlternarCompartilhar(Fonte::Camera),
                ),
                botao_icone_cor(
                    if vendo_cam {
                        &icones::OLHO
                    } else {
                        &icones::OLHO_FECHADO
                    },
                    if vendo_cam {
                        "Ocultar sua câmera"
                    } else {
                        "Mostrar sua câmera"
                    },
                    vendo_cam,
                    cor_cam,
                    Message::VerPropria(Fonte::Camera, !vendo_cam),
                ),
            ]
            .spacing(3)
            .align_y(Alignment::Center),
        )
        .padding([3, 4])
        .style(tema::ilha_dock(Some(cor_cam)))
        .into()
    } else {
        pilula_acao(
            &icones::CAM,
            if matches!(s.eu.camera.estado, EstadoEu::Abrindo(_)) {
                "Abrindo câmera…"
            } else {
                "Câmera"
            },
            s.eu.camera.ativo(),
            tema::ALERTA,
            (pode || s.eu.camera.ativo()).then_some(Message::AlternarCompartilhar(Fonte::Camera)),
        )
    };

    let mut r = row![ilha_tela, ilha_cam]
        .spacing(8)
        .align_y(Alignment::Center);

    // Ilha 3: Transmissões ao vivo dos amigos (1 clique abre/fecha)
    let outras: Vec<_> = s.outras().collect();
    if !outras.is_empty() {
        let mut grupo_outros = row![].spacing(4).align_y(Alignment::Center);
        for (emissor, t) in outras {
            let cor = tema::cor_de(&s.dono(*emissor).to_string());
            let vendo = s.assistindo(*emissor);
            grupo_outros = grupo_outros.push(pilula_acao(
                if t.camera {
                    &icones::CAM
                } else {
                    &icones::TELA
                },
                t.nome.as_str(),
                vendo,
                cor,
                Some(if vendo {
                    Message::Fechar(*emissor)
                } else {
                    Message::Assistir(*emissor)
                }),
            ));
        }
        r = r.push(
            container(grupo_outros)
                .padding([3, 4])
                .style(tema::ilha_dock(None)),
        );
    }

    // Ilha 4: Reações rápidas (ícones exclusivos nas 5 cores do espectro)
    if s.con == Conexao::NaSala {
        let alvo_reacao = match s.destaque {
            Some(AlvoTile::Remoto(e)) => Some(e),
            Some(AlvoTile::Propria(Fonte::Tela)) => s.eu.tela.meu_emissor,
            Some(AlvoTile::Propria(Fonte::Camera)) => s.eu.camera.meu_emissor,
            None => s
                .tiles
                .first()
                .map(|t| t.emissor)
                .or(s.eu.tela.meu_emissor),
        };
        r = r.push(
            container(botoes_reacao(alvo_reacao))
                .padding([3, 6])
                .style(tema::ilha_dock(None)),
        );
    }

    // `conteudo` vem primeiro no `stack!` para que o tamanho da dock acompanhe exatamente
    // as ilhas; `AuraDock` desenha por cima apenas a borda espectral e micro-partículas
    // (centro 100% transparente e sem interceptar cliques).
    let conteudo = container(r)
        .padding([6, 10])
        .style(tema::barra_dock(s.eu.no_ar()));
    let aura = canvas(enfeites::AuraDock {
        no_ar: s.eu.no_ar(),
        vu: s.eu.vu,
        pausado: app.minimizada,
        reduzir: app.reduzir,
    })
    .width(Fill)
    .height(Fill);

    stack![conteudo, aura].into()
}

/// Cinco botões compactos de reação com ícones próprios nas cores da aurora (atalhos 1..5).
fn botoes_reacao(alvo: Option<motor::PeerId>) -> El<'static> {
    let icones_reacao = [
        &*icones::FOGO,
        &*icones::FAISCA,
        &*icones::CHECK,
        &*icones::RAIO,
        &*icones::CORACAO,
    ];
    let mut r = row![].spacing(2).align_y(Alignment::Center);
    for tipo in 0u8..5 {
        let (nome, cor) = sala::estilo_reacao(tipo);
        let b = button(icone(icones_reacao[tipo as usize], 14.5, cor))
            .padding(6)
            .style(tema::botao_icone_cor(false, cor))
            .on_press(Message::EnviarReacao(alvo, tipo));
        r = r.push(
            tooltip(
                b,
                container(text(format!("{nome} ({})", tipo + 1)).size(12))
                    .padding([3, 7])
                    .style(tema::dica),
                tooltip::Position::Top,
            )
            .gap(6),
        );
    }
    r.into()
}

// ---------------------------------------------------------------- layout adaptativo (prioridade para telas + tira de câmeras)

enum ItemPalco<'a> {
    Remoto(&'a Tile, bool), // (tile, eh_camera)
    Propria(Fonte, VistaPropria),
}

impl ItemPalco<'_> {
    fn alvo(&self) -> AlvoTile {
        match self {
            ItemPalco::Remoto(t, _) => AlvoTile::Remoto(t.emissor),
            ItemPalco::Propria(f, _) => AlvoTile::Propria(*f),
        }
    }

    fn eh_camera(&self) -> bool {
        match self {
            ItemPalco::Remoto(_, cam) => *cam,
            ItemPalco::Propria(f, _) => *f == Fonte::Camera,
        }
    }

    fn renderizar<'a>(self, app: &'a App, s: &'a Sala, compacto: bool) -> El<'a>
    where
        Self: 'a,
    {
        let modo = if compacto {
            ModoTile::Tira
        } else {
            ModoTile::Palco
        };
        match self {
            ItemPalco::Remoto(t, _) => tile_remoto(app, s, t, modo),
            ItemPalco::Propria(f, v) => tile_proprio(app, s, f, v, modo),
        }
    }
}

/// Organiza os tiles no palco dando prioridade às transmissões de tela e colocando
/// câmeras numa tira lateral (janelas largas) ou inferior (janelas estreitas), recolhível.
fn layout_adaptativo<'a>(app: &'a App, s: &'a Sala, tamanho: Size) -> El<'a> {
    const ESPACO: f32 = 10.0;

    let mut todos: Vec<ItemPalco<'a>> = Vec::new();
    // Telas remotas primeiro, depois sua tela, depois câmeras remotas e sua câmera.
    for t in &s.tiles {
        if !s.esta_solto(AlvoTile::Remoto(t.emissor)) {
            todos.push(ItemPalco::Remoto(t, s.eh_camera(t.emissor)));
        }
    }
    if let Some(v) = s.motor.vista_propria(Fonte::Tela) {
        if !s.esta_solto(AlvoTile::Propria(Fonte::Tela)) {
            todos.push(ItemPalco::Propria(Fonte::Tela, v));
        }
    }
    if let Some(v) = s.motor.vista_propria(Fonte::Camera) {
        if !s.esta_solto(AlvoTile::Propria(Fonte::Camera)) {
            todos.push(ItemPalco::Propria(Fonte::Camera, v));
        }
    }
    if todos.is_empty() {
        return space().into();
    }

    // 1. Destaque manual: o item escolhido ocupa o palco principal e o restante vai para a tira.
    if let Some(dest) = s.destaque {
        if let Some(pos) = todos.iter().position(|it| it.alvo() == dest) {
            let principal = todos.remove(pos);
            return palco_com_tira(app, s, vec![principal], todos, tamanho, ESPACO, "Outros");
        }
    }

    // 2. Separação automática: transmissões de tela têm prioridade no palco principal;
    // câmeras vão para a tira lateral/inferior para não disputar espaço com a live.
    let mut telas = Vec::new();
    let mut cameras = Vec::new();
    for it in todos {
        if it.eh_camera() {
            cameras.push(it);
        } else {
            telas.push(it);
        }
    }

    if !telas.is_empty() && !cameras.is_empty() {
        return palco_com_tira(app, s, telas, cameras, tamanho, ESPACO, "Câmeras");
    }

    // 3. Só telas ou só câmeras: grade 16:9 sem rolagem preenchendo o palco.
    let itens = if !telas.is_empty() { telas } else { cameras };
    grade_itens(app, s, itens, tamanho, ESPACO)
}

fn palco_com_tira<'a>(
    app: &'a App,
    s: &'a Sala,
    principais: Vec<ItemPalco<'a>>,
    secundarios: Vec<ItemPalco<'a>>,
    tamanho: Size,
    espaco: f32,
    titulo_tira: &'static str,
) -> El<'a> {
    if secundarios.is_empty() {
        return grade_itens(app, s, principais, tamanho, espaco);
    }

    let n_sec = secundarios.len();
    let lateral = tamanho.width >= 940.0 && tamanho.width >= tamanho.height * 1.15;

    // Tira recolhida: só uma pílula discreta no canto para reabrir as câmeras.
    if !s.tira_cameras_aberta {
        let grade = grade_itens(app, s, principais, tamanho, espaco);
        let botao_abrir = button(
            row![
                icone(&icones::CAM, 14.0, tema::FOCO),
                text(format!("{titulo_tira} ({n_sec})"))
                    .size(12.5)
                    .font(tema::FONTE_600),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        )
        .padding([6, 10])
        .style(tema::pilula(true, tema::FOCO))
        .on_press(Message::AlternarTiraCameras);

        return stack![
            grade,
            container(row![
                space::horizontal(),
                column![botao_abrir, space::vertical()],
            ])
            .padding(8)
            .width(Fill)
            .height(Fill),
        ]
        .into();
    }

    let cabecalho_tira = row![
        text(format!("{titulo_tira} ({n_sec})"))
            .size(12)
            .font(tema::FONTE_600)
            .color(tema::APAGADO),
        space::horizontal(),
        botao_icone(
            &icones::X,
            "Recolher tira",
            false,
            Message::AlternarTiraCameras,
        ),
    ]
    .align_y(Alignment::Center);

    if lateral {
        // Janela larga: tira de câmeras na direita (220..270 px), tela dominante na esquerda.
        let tira_w = (tamanho.width * 0.21).clamp(215.0, 270.0);
        let card_h = (tira_w * 9.0 / 16.0).clamp(120.0, 165.0);
        let area_principal =
            Size::new((tamanho.width - tira_w - espaco).max(200.0), tamanho.height);

        let mut col_tira = column![cabecalho_tira].spacing(8);
        for it in secundarios {
            col_tira = col_tira.push(
                container(it.renderizar(app, s, true))
                    .width(tira_w)
                    .height(card_h),
            );
        }
        row![
            container(grade_itens(app, s, principais, area_principal, espaco))
                .width(Fill)
                .height(Fill),
            container(scrollable(col_tira).height(Fill).style(tema::rolagem))
                .width(tira_w)
                .height(Fill),
        ]
        .spacing(espaco)
        .into()
    } else {
        // Janela estreita ou vertical: tira horizontal embaixo, tela nunca fica esmagada.
        let tira_h = (tamanho.height * 0.24).clamp(120.0, 165.0);
        let card_h = (tira_h - 28.0).max(90.0);
        let card_w = card_h * 16.0 / 9.0;
        let area_principal =
            Size::new(tamanho.width, (tamanho.height - tira_h - espaco).max(180.0));

        let mut linha_cards = row![].spacing(8);
        for it in secundarios {
            linha_cards = linha_cards.push(
                container(it.renderizar(app, s, true))
                    .width(card_w)
                    .height(card_h),
            );
        }
        column![
            container(grade_itens(app, s, principais, area_principal, espaco))
                .width(Fill)
                .height(Fill),
            column![
                cabecalho_tira,
                scrollable(linha_cards)
                    .direction(scrollable::Direction::Horizontal(
                        scrollable::Scrollbar::new().width(4).scroller_width(4),
                    ))
                    .width(Fill)
                    .style(tema::rolagem),
            ]
            .spacing(4)
            .height(tira_h),
        ]
        .spacing(espaco)
        .into()
    }
}

fn grade_itens<'a>(
    app: &'a App,
    s: &'a Sala,
    itens: Vec<ItemPalco<'a>>,
    tamanho: Size,
    espaco: f32,
) -> El<'a> {
    let n = itens.len();
    let (colunas, w, h) = sala::grade(n, tamanho.width, tamanho.height, espaco);
    let mut linhas = column![].spacing(espaco).align_x(Alignment::Center);
    let mut iter = itens.into_iter().peekable();
    while iter.peek().is_some() {
        let mut r = row![].spacing(espaco);
        for it in iter.by_ref().take(colunas.max(1)) {
            r = r.push(container(it.renderizar(app, s, false)).width(w).height(h));
        }
        linhas = linhas.push(r);
    }
    container(linhas).center(Fill).into()
}

// ---------------------------------------------------------------- tiles (palco, tira, tela cheia e janela solta)

#[derive(Debug, Clone, Copy, PartialEq)]
enum ModoTile {
    Palco,
    Tira,
    Cheia,
    Solta(window::Id, JanelaSolta),
}

fn tile_proprio<'a>(
    app: &'a App,
    s: &'a Sala,
    fonte: Fonte,
    v: VistaPropria,
    modo: ModoTile,
) -> El<'a> {
    let cor = s
        .voce
        .map(|id| tema::cor_de(&id.to_string()))
        .unwrap_or(tema::GEADA);
    let alvo = AlvoTile::Propria(fonte);
    let compacto = modo == ModoTile::Tira;
    let nome = if v.camera { "Sua câmera" } else { "Sua tela" };
    let (pausado, opacidade) = match modo {
        ModoTile::Solta(_, j) => (j.minimizada, if cfg!(windows) { 1.0 } else { j.opacidade }),
        _ => (app.minimizada, 1.0),
    };
    let imagem = shader(video::Tela {
        painel: v.painel,
        criado: v.desde,
        espelhar: v.camera,
        reduzir: app.reduzir,
        pausado,
        opacidade,
    })
    .width(Fill)
    .height(Fill);

    let mut controles = row![].spacing(2).align_y(Alignment::Center);
    match modo {
        ModoTile::Solta(wid, j) => {
            let pct = (j.opacidade * 100.0).round() as u32;
            controles = controles
                .push(botao_icone(
                    &icones::OPACIDADE,
                    if pct < 100 {
                        "Alternar opacidade do PiP"
                    } else {
                        "Deixar janela semi-transparente (PiP)"
                    },
                    j.opacidade < 0.99,
                    Message::OpacidadeJanela(wid),
                ))
                .push(botao_icone(
                    &icones::MOLDURA,
                    if j.moldura_limpa {
                        "Mostrar borda da janela"
                    } else {
                        "Moldura limpa (sem barra; arraste pelo vídeo)"
                    },
                    j.moldura_limpa,
                    Message::MolduraJanela(wid),
                ))
                .push(botao_icone(
                    &icones::FIXAR,
                    if j.fixa {
                        "Desafixar do topo"
                    } else {
                        "Fixar sempre no topo (PiP)"
                    },
                    j.fixa,
                    Message::FixarJanela(wid),
                ))
                .push(botao_icone(
                    &icones::ACOPLAR,
                    "Reacoplar na janela principal",
                    false,
                    Message::Acoplar(wid),
                ))
                .push(botao_icone(
                    &icones::CHEIA,
                    if j.cheia {
                        "Sair da tela cheia"
                    } else {
                        "Tela cheia"
                    },
                    j.cheia,
                    Message::TelaCheiaJanela(wid),
                ));
        }
        ModoTile::Cheia => {
            controles = controles.push(botao_icone(
                &icones::CHEIA,
                "Sair da tela cheia",
                true,
                Message::TelaCheia(alvo),
            ));
        }
        ModoTile::Palco | ModoTile::Tira => {
            controles = controles
                .push(botao_icone(
                    &icones::DESTAQUE,
                    "Destacar",
                    s.destaque == Some(alvo),
                    Message::Destacar(alvo),
                ))
                .push(botao_icone(
                    &icones::SOLTAR,
                    "Destacar em janela separada (detach)",
                    false,
                    Message::Soltar(alvo),
                ));
            if !compacto {
                controles = controles.push(botao_icone(
                    &icones::CHEIA,
                    "Tela cheia",
                    false,
                    Message::TelaCheia(alvo),
                ));
            }
            controles = controles.push(botao_icone(
                &icones::X,
                "Esconder prévia (você continua no ar)",
                false,
                Message::VerPropria(fonte, false),
            ));
        }
    }

    let mut linha = row![
        container(space().width(7).height(7)).style(move |_: &iced::Theme| container::Style {
            background: Some(cor.into()),
            border: iced::border::rounded(4),
            ..Default::default()
        }),
        text(nome)
            .size(if compacto { 12.5 } else { 14.0 })
            .font(tema::FONTE_600)
            .wrapping(text::Wrapping::None),
    ]
    .spacing(7)
    .align_y(Alignment::Center);

    if !compacto {
        linha = linha
            .push(
                container(text("você").size(11.5).font(tema::FONTE_600))
                    .padding([2, 8])
                    .style(tema::selo(true)),
            )
            .push(
                text("só você vê")
                    .size(12)
                    .color(tema::MEDIDAS)
                    .wrapping(text::Wrapping::None),
            );
    }
    linha = linha.push(space::horizontal()).push(controles);

    let barra = container(linha)
        .padding(Padding {
            top: if compacto { 14.0 } else { 20.0 },
            bottom: 5.0,
            left: 10.0,
            right: 5.0,
        })
        .width(Fill)
        .style(tema::barra_tile);

    envolver_tile(
        app,
        s,
        alvo,
        modo,
        stack![imagem],
        nome,
        barra.into(),
        false,
    )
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

fn tile_remoto<'a>(app: &'a App, s: &'a Sala, t: &'a Tile, modo: ModoTile) -> El<'a> {
    let nome = s
        .no_ar
        .get(&t.emissor)
        .map(|x| x.nome.as_str())
        .unwrap_or("…");
    let cor = tema::cor_de(&s.dono(t.emissor).to_string());
    let e = t.emissor;
    let alvo = AlvoTile::Remoto(e);
    let compacto = modo == ModoTile::Tira;
    let (pausado, opacidade) = match modo {
        ModoTile::Solta(_, j) => (j.minimizada, if cfg!(windows) { 1.0 } else { j.opacidade }),
        _ => (app.minimizada, 1.0),
    };
    let imagem = shader(video::Tela {
        painel: t.painel.clone(),
        criado: t.criado,
        espelhar: false,
        reduzir: app.reduzir,
        pausado,
        opacidade,
    })
    .width(Fill)
    .height(Fill);

    let mut controles = row![].spacing(2).align_y(Alignment::Center);
    if t.com_som {
        controles = controles.push(botao_icone(
            if t.mudo { &icones::MUDO } else { &icones::SOM },
            if t.mudo { "Voltar o som" } else { "Silenciar" },
            t.mudo,
            Message::Mudo(e),
        ));
        if !compacto {
            controles = controles
                .push(
                    slider(0.0..=1.0, if t.mudo { 0.0 } else { t.volume }, move |v| {
                        Message::Volume(e, v)
                    })
                    .step(0.01_f32)
                    .width(78)
                    .style(tema::volume),
                )
                .push(botao_icone(
                    &icones::SOLO,
                    "Ouvir só esta (silencia as outras)",
                    false,
                    Message::Solo(e),
                ));
        }
    }

    match modo {
        ModoTile::Solta(wid, j) => {
            controles = controles
                .push(botao_icone(
                    &icones::OPACIDADE,
                    if j.opacidade < 0.99 {
                        "Alternar opacidade do PiP"
                    } else {
                        "Deixar janela semi-transparente (PiP)"
                    },
                    j.opacidade < 0.99,
                    Message::OpacidadeJanela(wid),
                ))
                .push(botao_icone(
                    &icones::MOLDURA,
                    if j.moldura_limpa {
                        "Mostrar borda da janela"
                    } else {
                        "Moldura limpa (sem barra; arraste pelo vídeo)"
                    },
                    j.moldura_limpa,
                    Message::MolduraJanela(wid),
                ))
                .push(botao_icone(
                    &icones::FIXAR,
                    if j.fixa {
                        "Desafixar do topo"
                    } else {
                        "Fixar sempre no topo (PiP)"
                    },
                    j.fixa,
                    Message::FixarJanela(wid),
                ))
                .push(botao_icone(
                    &icones::ACOPLAR,
                    "Reacoplar na janela principal",
                    false,
                    Message::Acoplar(wid),
                ))
                .push(botao_icone(
                    &icones::CHEIA,
                    if j.cheia {
                        "Sair da tela cheia"
                    } else {
                        "Tela cheia"
                    },
                    j.cheia,
                    Message::TelaCheiaJanela(wid),
                ))
                .push(botao_icone(
                    &icones::X,
                    "Fechar transmissão",
                    false,
                    Message::Fechar(e),
                ));
        }
        ModoTile::Cheia => {
            controles = controles
                .push(botao_icone(
                    &icones::CHEIA,
                    "Sair da tela cheia",
                    true,
                    Message::TelaCheia(alvo),
                ))
                .push(botao_icone(&icones::X, "Fechar", false, Message::Fechar(e)));
        }
        ModoTile::Palco | ModoTile::Tira => {
            controles = controles
                .push(botao_icone(
                    &icones::DESTAQUE,
                    "Destacar (as outras vão para a tira)",
                    s.destaque == Some(alvo),
                    Message::Destacar(alvo),
                ))
                .push(botao_icone(
                    &icones::SOLTAR,
                    "Destacar em janela separada (detach)",
                    false,
                    Message::Soltar(alvo),
                ));
            if !compacto {
                controles = controles.push(botao_icone(
                    &icones::CHEIA,
                    "Tela cheia",
                    false,
                    Message::TelaCheia(alvo),
                ));
            }
            controles =
                controles.push(botao_icone(&icones::X, "Fechar", false, Message::Fechar(e)));
        }
    }

    let mut linha = row![
        container(space().width(7).height(7)).style(move |_: &iced::Theme| container::Style {
            background: Some(cor.into()),
            border: iced::border::rounded(4),
            ..Default::default()
        }),
        text(nome)
            .size(if compacto { 12.5 } else { 14.0 })
            .font(tema::FONTE_600)
            .wrapping(text::Wrapping::None),
    ]
    .spacing(7)
    .align_y(Alignment::Center);

    if !compacto {
        linha = linha.push(
            // sem imagem, o estado já está escrito no meio do tile
            text(if t.estado == EstadoTile::Recebendo {
                medidas_tile(t)
            } else {
                String::new()
            })
            .size(12)
            .color(if matches!(t.estado, EstadoTile::Erro(_)) {
                tema::ERRO
            } else {
                tema::MEDIDAS
            })
            .wrapping(text::Wrapping::None),
        );
    }
    linha = linha.push(space::horizontal()).push(controles);

    let barra = container(linha)
        .padding(Padding {
            top: if compacto { 14.0 } else { 20.0 },
            bottom: 5.0,
            left: 10.0,
            right: 5.0,
        })
        .width(Fill)
        .style(tema::barra_tile);

    let mut camadas = stack![imagem];
    if t.estado != EstadoTile::Recebendo {
        camadas = camadas.push(
            container(
                column![
                    bola(nome, cor, if compacto { 32.0 } else { 44.0 }),
                    text(medidas_tile(t))
                        .size(if compacto { 12.0 } else { 13.5 })
                        .color(tema::APAGADO),
                ]
                .spacing(8)
                .align_x(Alignment::Center),
            )
            .center(Fill),
        );
    }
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
    // sem imagem, os controles ficam à vista: é a hora de fechar ou esperar
    let sempre = t.estado != EstadoTile::Recebendo;
    envolver_tile(app, s, alvo, modo, camadas, nome, barra.into(), sempre)
}

/// Quanto tempo de mouse parado esconde os controles na tela cheia.
const PARADO: f32 = 2.5;

/// A moldura comum dos tiles: a barra só com o mouse em cima (na tela cheia, some junto
/// com o cursor quando ele para), o nome sempre à vista quando há mais de uma imagem, e
/// dois cliques para a tela cheia.
#[allow(clippy::too_many_arguments)]
fn envolver_tile<'a>(
    app: &'a App,
    s: &'a Sala,
    alvo: AlvoTile,
    modo: ModoTile,
    imagem: iced::widget::Stack<'a, Message>,
    nome: &'a str,
    barra: El<'a>,
    sempre: bool,
) -> El<'a> {
    let compacto = modo == ModoTile::Tira;
    let (cheia, alternar, pausado, arrastar_janela, moldura_limpa) = match modo {
        ModoTile::Solta(wid, j) => (
            j.cheia,
            Message::TelaCheiaJanela(wid),
            j.minimizada,
            j.moldura_limpa.then_some(wid),
            j.moldura_limpa,
        ),
        ModoTile::Cheia => (true, Message::TelaCheia(alvo), app.minimizada, None, false),
        ModoTile::Palco | ModoTile::Tira => (false, Message::TelaCheia(alvo), app.minimizada, None, false),
    };
    let emissor_alvo = match alvo {
        AlvoTile::Remoto(e) => Some(e),
        AlvoTile::Propria(Fonte::Tela) => s.eu.tela.meu_emissor,
        AlvoTile::Propria(Fonte::Camera) => s.eu.camera.meu_emissor,
    };
    let pings: Vec<enfeites::PingOverlay> = emissor_alvo
        .map(|em| {
            s.pings
                .iter()
                .filter(|p| p.emissor == em)
                .map(|p| enfeites::PingOverlay {
                    de: p.de,
                    nome: p.nome.clone(),
                    cor: p.cor,
                    x: p.x,
                    y: p.y,
                    traco: p.traco,
                    inicio: p.inicio,
                    criado: p.criado,
                })
                .collect()
        })
        .unwrap_or_default();
    let reacoes: Vec<enfeites::ReacaoOverlay> = emissor_alvo
        .map(|em| {
            s.reacoes
                .iter()
                .filter(|r| r.alvo == Some(em))
                .map(|r| enfeites::ReacaoOverlay {
                    id: r.id,
                    nome: r.nome.clone(),
                    cor: r.cor,
                    tipo: r.tipo,
                    criado: r.criado,
                })
                .collect()
        })
        .unwrap_or_default();
    let imagem = imagem.push(
        canvas(enfeites::OverlayTile {
            emissor_ping: emissor_alvo,
            arrastar_janela,
            pings,
            reacoes,
            pausado,
            reduzir: app.reduzir,
        })
        .width(Fill)
        .height(Fill),
    );

    let parado = cheia && movimento::decorrido(app.mexeu, app.agora) > PARADO;
    let embaixo = |e: El<'a>| column![space::vertical(), e];

    let corpo = if sempre {
        hover(imagem.push(embaixo(barra)), space())
    } else {
        let com_nome = !moldura_limpa && (compacto || (modo == ModoTile::Palco && s.tiles_no_palco() > 1));
        let base = imagem.push(com_nome.then(|| {
            embaixo(
                container(
                    text(nome)
                        .size(if compacto { 12.0 } else { 13.0 })
                        .font(tema::FONTE_600)
                        .wrapping(text::Wrapping::None),
                )
                .padding([3, 8])
                .style(tema::nome_tile)
                .into(),
            )
            .padding(6)
        }));
        let barra: El<'a> = if parado {
            space().into()
        } else {
            embaixo(barra).into()
        };
        hover(base, barra)
    };

    let mut area = mouse_area(corpo).on_double_click(alternar);
    if cheia {
        area = area.on_move(|_| Message::MouseMexeu);
    }
    if parado {
        area = area.interaction(iced::mouse::Interaction::Hidden);
    }
    let destacado = s.destaque == Some(alvo) && modo == ModoTile::Palco;
    let pip_transparente =
        cfg!(not(windows)) && matches!(modo, ModoTile::Solta(_, j) if j.opacidade < 0.99);
    container(area)
        .width(Fill)
        .height(Fill)
        .padding(if matches!(modo, ModoTile::Solta(_, _) | ModoTile::Cheia) {
            0
        } else {
            1
        })
        .clip(true)
        .style(move |t| {
            if pip_transparente {
                container::Style {
                    background: Some(Color::TRANSPARENT.into()),
                    ..Default::default()
                }
            } else {
                tema::moldura_tile(destacado)(t)
            }
        })
        .into()
}
