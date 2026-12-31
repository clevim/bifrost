//! Identidade visual: as cores do `:root` da página web de hoje (docs/referencia-web-v1.md),
//! a fonte e os estilos dos widgets.
//!
//! Regra herdada da web: o espectro é o único enfeite, e significa uma coisa só, AO VIVO.

use iced::border::{self, Border};
use iced::widget::{button, container, scrollable, slider, text_input};
use iced::{color, Background, Color, Font, Shadow, Theme, Vector};

pub const CEU: Color = color!(0x121829);
pub const CHAO: Color = color!(0x0d1220);
pub const SUP: Color = color!(0x1a2236);
pub const SUP2: Color = color!(0x222b42);
pub const LINHA: Color = color!(0x29324a);
pub const GEADA: Color = color!(0xe2e8f3);
pub const APAGADO: Color = color!(0x8b97ae);
pub const FOCO: Color = color!(0x5ec4ff);
pub const ALERTA: Color = color!(0xffc56b);
pub const ERRO: Color = color!(0xff7a7a);
// fora do :root, também da web
pub const BORDA_HOVER: Color = color!(0x3a4562);
pub const SELECIONADO: Color = color!(0x18283f);
pub const OK: Color = color!(0x7fe0a0);
pub const AVISO_FUNDO: Color = color!(0x2c2416);
pub const MEDIDAS: Color = color!(0xc5cdda);

/// `--espectro`: `linear-gradient(90deg,#ff7a7a,#ffc56b 25%,#7fe0a0 50%,#5ec4ff 75%,#a68bff)`.
pub const ESPECTRO: [(f32, Color); 5] = [
    (0.0, color!(0xff7a7a)),
    (0.25, color!(0xffc56b)),
    (0.5, color!(0x7fe0a0)),
    (0.75, color!(0x5ec4ff)),
    (1.0, color!(0xa68bff)),
];

/// `CORES` da web: a cor de cada pessoa sai do hash do id.
pub const CORES: [Color; 5] = [
    color!(0xff7a7a),
    color!(0xffc56b),
    color!(0x7fe0a0),
    color!(0x5ec4ff),
    color!(0xa68bff),
];

/// `--r`.
pub const RAIO: f32 = 10.0;

/// Mesma conta da web: `[...String(id)].reduce((a, c) => a + c.charCodeAt(0), 0) % 5`.
pub fn cor_de(id: &str) -> Color {
    let soma: u32 = id.encode_utf16().map(u32::from).sum();
    CORES[(soma % CORES.len() as u32) as usize]
}

/// Mistura linear (no sRGB, como o CSS faz por padrão).
pub fn misturar(a: Color, b: Color, t: f32) -> Color {
    let t = t.clamp(0.0, 1.0);
    Color {
        r: a.r + (b.r - a.r) * t,
        g: a.g + (b.g - a.g) * t,
        b: a.b + (b.b - a.b) * t,
        a: a.a + (b.a - a.a) * t,
    }
}

pub fn alfa(c: Color, a: f32) -> Color {
    Color { a: c.a * a, ..c }
}

/// Instrument Sans (OFL), embutida em `main.rs`.
pub const FONTE: Font = Font::with_name("Instrument Sans");
pub const FONTE_500: Font = Font {
    weight: iced::font::Weight::Medium,
    ..FONTE
};
pub const FONTE_600: Font = Font {
    weight: iced::font::Weight::Semibold,
    ..FONTE
};
pub const FONTE_700: Font = Font {
    weight: iced::font::Weight::Bold,
    ..FONTE
};

/// Tema do iced com a paleta do Bifröst (para os widgets que não recebem estilo próprio).
pub fn tema() -> Theme {
    Theme::custom(
        "Bifröst",
        iced::theme::Palette {
            background: CEU,
            text: GEADA,
            primary: FOCO,
            success: OK,
            warning: ALERTA,
            danger: ERRO,
        },
    )
}

// ---------------------------------------------------------------- contêineres

pub fn fundo_ceu(_: &Theme) -> container::Style {
    container::Style {
        background: Some(CEU.into()),
        text_color: Some(GEADA),
        ..Default::default()
    }
}

pub fn cabecalho(_: &Theme) -> container::Style {
    container::Style {
        background: Some(CEU.into()),
        border: Border {
            color: LINHA,
            width: 0.0,
            radius: 0.0.into(),
        },
        ..Default::default()
    }
}

pub fn palco(_: &Theme) -> container::Style {
    container::Style {
        background: Some(CHAO.into()),
        ..Default::default()
    }
}

/// Linha de 1 px (bordas entre regiões).
pub fn linha(_: &Theme) -> container::Style {
    container::Style {
        background: Some(LINHA.into()),
        ..Default::default()
    }
}

/// O cartão "Sua tela" (`#eu`).
pub fn cartao(_: &Theme) -> container::Style {
    container::Style {
        background: Some(SUP.into()),
        border: border::rounded(RAIO + 1.0).color(LINHA).width(1.0),
        ..Default::default()
    }
}

pub fn cartao_entrada(_: &Theme) -> container::Style {
    container::Style {
        background: Some(alfa(CEU, 0.92).into()),
        border: border::rounded(14.0).color(LINHA).width(1.0),
        shadow: Shadow {
            color: Color::from_rgba(0.0, 0.0, 0.0, 0.45),
            offset: Vector::new(0.0, 18.0),
            blur_radius: 60.0,
        },
        ..Default::default()
    }
}

/// Faixa de aviso (amarela da web: fundo #2c2416, texto alerta).
pub fn aviso(_: &Theme) -> container::Style {
    container::Style {
        background: Some(AVISO_FUNDO.into()),
        text_color: Some(ALERTA),
        border: border::rounded(8.0).color(alfa(ALERTA, 0.35)).width(1.0),
        ..Default::default()
    }
}

pub fn erro_caixa(_: &Theme) -> container::Style {
    container::Style {
        background: Some(alfa(ERRO, 0.10).into()),
        text_color: Some(ERRO),
        border: border::rounded(8.0).color(alfa(ERRO, 0.35)).width(1.0),
        ..Default::default()
    }
}

/// Selo "fora do ar" / "no ar".
pub fn selo(no_ar: bool) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(if no_ar { alfa(ERRO, 0.14) } else { SUP2 }.into()),
        text_color: Some(if no_ar { ERRO } else { APAGADO }),
        border: border::rounded(999.0),
        ..Default::default()
    }
}

/// Bolinha com a inicial da pessoa.
pub fn bola(cor: Color) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(alfa(cor, 0.18).into()),
        text_color: Some(cor),
        border: border::rounded(999.0).color(alfa(cor, 0.55)).width(1.0),
        ..Default::default()
    }
}

/// O nome de quem aparece, sempre à vista num canto do tile.
pub fn nome_tile(_: &Theme) -> container::Style {
    container::Style {
        background: Some(Color::from_rgba(0.03, 0.04, 0.08, 0.66).into()),
        text_color: Some(GEADA),
        border: border::rounded(6.0),
        ..Default::default()
    }
}

/// A barra de cada tile (por cima da imagem, embaixo).
pub fn barra_tile(_: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Gradient(
            iced::gradient::Linear::new(iced::Radians(0.0))
                .add_stop(0.0, Color::from_rgba(0.03, 0.04, 0.08, 0.86))
                .add_stop(1.0, Color::from_rgba(0.03, 0.04, 0.08, 0.0))
                .into(),
        )),
        text_color: Some(GEADA),
        ..Default::default()
    }
}

pub fn moldura_tile(destacado: bool) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Color::BLACK.into()),
        border: border::rounded(RAIO)
            .color(if destacado { alfa(FOCO, 0.6) } else { LINHA })
            .width(1.0),
        ..Default::default()
    }
}

pub fn dica(_: &Theme) -> container::Style {
    container::Style {
        background: Some(SUP2.into()),
        text_color: Some(GEADA),
        border: border::rounded(6.0).color(LINHA).width(1.0),
        ..Default::default()
    }
}

/// Barra flutuante (pílulas sobre o palco).
pub fn barra_flutuante(_: &Theme) -> container::Style {
    container::Style {
        background: Some(alfa(CHAO, 0.92).into()),
        text_color: Some(GEADA),
        border: border::rounded(999.0).color(alfa(BORDA_HOVER, 0.85)).width(1.0),
        shadow: Shadow {
            color: Color::from_rgba(0.0, 0.0, 0.0, 0.50),
            offset: Vector::new(0.0, 10.0),
            blur_radius: 28.0,
        },
        ..Default::default()
    }
}

/// Cápsula da dock inferior (no ar, deixa a borda espectral da `AuraDock` brilhar limpa).
pub fn barra_dock(no_ar: bool) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(alfa(CHAO, 0.93).into()),
        text_color: Some(GEADA),
        border: border::rounded(999.0)
            .color(if no_ar {
                Color::TRANSPARENT
            } else {
                alfa(BORDA_HOVER, 0.82)
            })
            .width(1.0),
        shadow: Shadow {
            color: Color::from_rgba(0.0, 0.0, 0.0, if no_ar { 0.62 } else { 0.50 }),
            offset: Vector::new(0.0, 10.0),
            blur_radius: if no_ar { 34.0 } else { 28.0 },
        },
        ..Default::default()
    }
}

/// Mini-ilha agrupadora dentro da dock inferior (ex.: Tela + olho + trocar + som).
pub fn ilha_dock(cor: Option<Color>) -> impl Fn(&Theme) -> container::Style {
    move |_| {
        let (fundo, borda) = match cor {
            Some(c) => (misturar(SUP, c, 0.08), alfa(c, 0.38)),
            None => (alfa(SUP, 0.72), alfa(LINHA, 0.85)),
        };
        container::Style {
            background: Some(fundo.into()),
            text_color: Some(GEADA),
            border: border::rounded(999.0).color(borda).width(1.0),
            ..Default::default()
        }
    }
}

/// Moldura externa sutil da janela sem barra do SO (CSD).
pub fn moldura_janela(_: &Theme) -> container::Style {
    container::Style {
        background: Some(CEU.into()),
        text_color: Some(GEADA),
        border: Border {
            color: alfa(BORDA_HOVER, 0.75),
            width: 1.0,
            radius: 0.0.into(),
        },
        ..Default::default()
    }
}

/// Painel flutuante de ajustes (abre por cima do palco, sem sidebar fixa).
pub fn painel_flutuante(_: &Theme) -> container::Style {
    container::Style {
        background: Some(alfa(CEU, 0.95).into()),
        text_color: Some(GEADA),
        border: border::rounded(14.0).color(LINHA).width(1.0),
        shadow: Shadow {
            color: Color::from_rgba(0.0, 0.0, 0.0, 0.55),
            offset: Vector::new(-4.0, 12.0),
            blur_radius: 40.0,
        },
        ..Default::default()
    }
}

/// Escurece a sala atrás de uma janela modal.
pub fn veu(_: &Theme) -> container::Style {
    container::Style {
        background: Some(alfa(CHAO, 0.72).into()),
        ..Default::default()
    }
}

pub fn fundo_miniatura(_: &Theme) -> container::Style {
    container::Style {
        background: Some(CHAO.into()),
        border: border::rounded(6.0),
        ..Default::default()
    }
}

/// Cartão clicável (seletor de telas).
pub fn botao_cartao(_: &Theme, status: button::Status) -> button::Style {
    let ativo = matches!(status, button::Status::Hovered | button::Status::Pressed);
    button::Style {
        background: Some(if ativo { SELECIONADO } else { SUP }.into()),
        text_color: GEADA,
        border: border::rounded(RAIO)
            .color(if ativo { FOCO } else { LINHA })
            .width(1.0),
        shadow: Shadow::default(),
        snap: true,
    }
}

/// Pílula clicável (ao vivo, ações rápidas no dock/cabeçalho).
pub fn pilula(ativo: bool, cor_ativo: Color) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let hover = matches!(status, button::Status::Hovered | button::Status::Pressed);
        let (fundo, borda, texto) = if ativo {
            (
                alfa(cor_ativo, if hover { 0.26 } else { 0.17 }),
                alfa(cor_ativo, if hover { 0.85 } else { 0.55 }),
                cor_ativo,
            )
        } else if hover {
            (SUP2, BORDA_HOVER, GEADA)
        } else {
            (alfa(SUP, 0.9), LINHA, GEADA)
        };
        button::Style {
            background: Some(fundo.into()),
            text_color: if status == button::Status::Disabled {
                alfa(APAGADO, 0.55)
            } else {
                texto
            },
            border: border::rounded(999.0).color(borda).width(1.0),
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

// ---------------------------------------------------------------- botões

/// Botão comum (`button` da web: superfície com borda que acende no hover).
pub fn botao(_: &Theme, status: button::Status) -> button::Style {
    let (fundo, borda) = match status {
        button::Status::Active => (SUP, LINHA),
        button::Status::Hovered => (SUP2, BORDA_HOVER),
        button::Status::Pressed => (SUP2, FOCO),
        button::Status::Disabled => (alfa(SUP, 0.6), alfa(LINHA, 0.6)),
    };
    button::Style {
        background: Some(fundo.into()),
        text_color: if status == button::Status::Disabled {
            alfa(APAGADO, 0.8)
        } else {
            GEADA
        },
        border: border::rounded(RAIO).color(borda).width(1.0),
        shadow: Shadow::default(),
        snap: true,
    }
}

/// Ação principal ("Compartilhar minha tela", "Entrar"): azul gelo.
pub fn botao_principal(_: &Theme, status: button::Status) -> button::Style {
    let fundo = match status {
        button::Status::Active => FOCO,
        button::Status::Hovered => misturar(FOCO, Color::WHITE, 0.12),
        button::Status::Pressed => misturar(FOCO, CHAO, 0.12),
        button::Status::Disabled => alfa(FOCO, 0.35),
    };
    button::Style {
        background: Some(fundo.into()),
        text_color: CHAO,
        border: border::rounded(RAIO),
        shadow: Shadow::default(),
        snap: true,
    }
}

/// "Parar de compartilhar": vermelho suave.
pub fn botao_parar(_: &Theme, status: button::Status) -> button::Style {
    let (fundo, borda) = match status {
        button::Status::Active => (alfa(ERRO, 0.12), alfa(ERRO, 0.45)),
        button::Status::Hovered => (alfa(ERRO, 0.2), ERRO),
        button::Status::Pressed => (alfa(ERRO, 0.28), ERRO),
        button::Status::Disabled => (alfa(ERRO, 0.06), alfa(ERRO, 0.2)),
    };
    button::Style {
        background: Some(fundo.into()),
        text_color: ERRO,
        border: border::rounded(RAIO).color(borda).width(1.0),
        shadow: Shadow::default(),
        snap: true,
    }
}

/// Botão de ícone com cor de destaque personalizada.
pub fn botao_icone_cor(ativo: bool, cor: Color) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let fundo = match status {
            button::Status::Hovered | button::Status::Pressed => {
                Some(if ativo { alfa(cor, 0.28) } else { alfa(GEADA, 0.12) }.into())
            }
            _ if ativo => Some(alfa(cor, 0.18).into()),
            _ => None,
        };
        button::Style {
            background: fundo,
            text_color: if ativo { cor } else { GEADA },
            border: border::rounded(999.0),
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

/// Botão principal de um canal no ar dentro da ilha da dock: aceso na cor do canal
/// e vira vermelho-coral suave no hover (indica encerrar ao clicar).
pub fn botao_canal_vivo(cor: Color) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let hover = matches!(status, button::Status::Hovered | button::Status::Pressed);
        let c = if hover { ERRO } else { cor };
        button::Style {
            background: Some(alfa(c, if hover { 0.28 } else { 0.20 }).into()),
            text_color: c,
            border: border::rounded(999.0)
                .color(alfa(c, if hover { 0.85 } else { 0.55 }))
                .width(1.0),
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

/// Botões minimalistas de controle da janela (minimizar, maximizar, fechar).
pub fn botao_janela(perigo: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let hover = matches!(status, button::Status::Hovered | button::Status::Pressed);
        let fundo = if hover {
            Some(
                if perigo {
                    alfa(ERRO, 0.24)
                } else {
                    alfa(GEADA, 0.12)
                }
                .into(),
            )
        } else {
            None
        };
        button::Style {
            background: fundo,
            text_color: if hover && perigo { ERRO } else { APAGADO },
            border: border::rounded(7.0),
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

/// Opção de um grupo (Conteúdo: Jogo ou vídeo | Texto ou código).
pub fn botao_opcao(marcado: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let hover = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: Some(
                if marcado {
                    SELECIONADO
                } else if hover {
                    SUP2
                } else {
                    SUP
                }
                .into(),
            ),
            text_color: if marcado { GEADA } else { APAGADO },
            border: border::rounded(8.0)
                .color(if marcado { alfa(FOCO, 0.55) } else { LINHA })
                .width(1.0),
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

/// Título de seção que recolhe ("Sua tela", "Ao vivo").
pub fn botao_titulo(_: &Theme, status: button::Status) -> button::Style {
    button::Style {
        background: None,
        text_color: if status == button::Status::Hovered {
            GEADA
        } else {
            APAGADO
        },
        border: Border::default(),
        shadow: Shadow::default(),
        snap: true,
    }
}

/// Linha clicável sem fundo (pessoa, transmissão, programa de som).
pub fn botao_linha(selecionado: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let fundo = match status {
            button::Status::Hovered | button::Status::Pressed => Some(SUP2.into()),
            _ if selecionado => Some(SELECIONADO.into()),
            _ => None,
        };
        button::Style {
            background: fundo,
            text_color: GEADA,
            border: border::rounded(8.0),
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

pub fn botao_link(_: &Theme, status: button::Status) -> button::Style {
    button::Style {
        background: None,
        text_color: if status == button::Status::Hovered {
            GEADA
        } else {
            FOCO
        },
        border: Border::default(),
        shadow: Shadow::default(),
        snap: true,
    }
}

// ---------------------------------------------------------------- campos

pub fn campo(_: &Theme, status: text_input::Status) -> text_input::Style {
    let borda = match status {
        text_input::Status::Focused { .. } => FOCO,
        text_input::Status::Hovered => BORDA_HOVER,
        _ => LINHA,
    };
    text_input::Style {
        background: Background::Color(CHAO),
        border: border::rounded(RAIO).color(borda).width(1.0),
        icon: APAGADO,
        placeholder: alfa(APAGADO, 0.75),
        value: GEADA,
        selection: alfa(FOCO, 0.35),
    }
}

pub fn volume(_: &Theme, status: slider::Status) -> slider::Style {
    let mao = match status {
        slider::Status::Active => GEADA,
        _ => Color::WHITE,
    };
    slider::Style {
        rail: slider::Rail {
            backgrounds: (FOCO.into(), alfa(GEADA, 0.22).into()),
            width: 3.0,
            border: border::rounded(2.0),
        },
        handle: slider::Handle {
            shape: slider::HandleShape::Circle { radius: 6.0 },
            background: mao.into(),
            border_width: 0.0,
            border_color: Color::TRANSPARENT,
        },
    }
}

pub fn rolagem(_: &Theme, status: scrollable::Status) -> scrollable::Style {
    let ativo = matches!(
        status,
        scrollable::Status::Hovered { .. } | scrollable::Status::Dragged { .. }
    );
    let trilho = scrollable::Rail {
        background: None,
        border: Border::default(),
        scroller: scrollable::Scroller {
            background: (if ativo { BORDA_HOVER } else { alfa(LINHA, 0.8) }).into(),
            border: border::rounded(3.0),
        },
    };
    scrollable::Style {
        container: container::Style::default(),
        vertical_rail: trilho,
        horizontal_rail: trilho,
        gap: None,
        auto_scroll: scrollable::AutoScroll {
            background: SUP2.into(),
            border: border::rounded(999.0).color(LINHA).width(1.0),
            shadow: Shadow::default(),
            icon: GEADA,
        },
    }
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn cor_igual_a_da_web() {
        // "a" = 97 → 97 % 5 = 2 → #7fe0a0
        assert_eq!(cor_de("a"), CORES[2]);
        // "ab" = 97 + 98 = 195 → 0 → #ff7a7a
        assert_eq!(cor_de("ab"), CORES[0]);
        // "12" = 49 + 50 = 99 → 4
        assert_eq!(cor_de("12"), CORES[4]);
    }
}
