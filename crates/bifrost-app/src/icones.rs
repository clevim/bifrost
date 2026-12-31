//! Ícones da web de hoje (SVG inline, traço de 2 px, cantos redondos), copiados do
//! `lobby.html` original. A cor vem do estilo do widget (`svg::Style::color`).

use std::sync::LazyLock;

use iced::widget::svg;

macro_rules! icone {
    ($nome:ident, $corpo:expr) => {
        pub static $nome: LazyLock<svg::Handle> = LazyLock::new(|| {
            svg::Handle::from_memory(
                concat!(
                    r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">"##,
                    $corpo,
                    "</svg>"
                )
                .as_bytes(),
            )
        });
    };
}

icone!(
    SOM,
    r#"<path d="M11 4.7a.7.7 0 0 0-1.2-.5L6.4 7.6a1.4 1.4 0 0 1-1 .4H3a1 1 0 0 0-1 1v6a1 1 0 0 0 1 1h2.4a1.4 1.4 0 0 1 1 .4l3.4 3.4a.7.7 0 0 0 1.2-.5z"/><path d="M16 9a5 5 0 0 1 0 6"/><path d="M19.4 18.4a9 9 0 0 0 0-12.8"/>"#
);
icone!(
    MUDO,
    r#"<path d="M11 4.7a.7.7 0 0 0-1.2-.5L6.4 7.6a1.4 1.4 0 0 1-1 .4H3a1 1 0 0 0-1 1v6a1 1 0 0 0 1 1h2.4a1.4 1.4 0 0 1 1 .4l3.4 3.4a.7.7 0 0 0 1.2-.5z"/><path d="m22 9-6 6m0-6 6 6"/>"#
);
icone!(
    CHEIA,
    r#"<path d="M8 3H5a2 2 0 0 0-2 2v3m18 0V5a2 2 0 0 0-2-2h-3M3 16v3a2 2 0 0 0 2 2h3m8 0h3a2 2 0 0 0 2-2v-3"/>"#
);
icone!(X, r#"<path d="M18 6 6 18M6 6l12 12"/>"#);
icone!(
    DESTAQUE,
    r#"<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M15 4v16"/>"#
);
icone!(
    SOLO,
    r#"<path d="M3 14h3a2 2 0 0 1 2 2v3a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-7a9 9 0 0 1 18 0v7a2 2 0 0 1-2 2h-1a2 2 0 0 1-2-2v-3a2 2 0 0 1 2-2h3"/>"#
);
icone!(
    TELA,
    r#"<path d="M13 3H4a2 2 0 0 0-2 2v10a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2v-3M8 21h8m-4-4v4M17 8l5-5m-5 0h5v5"/>"#
);
icone!(
    PARAR,
    r#"<rect x="6" y="6" width="12" height="12" rx="2.5"/>"#
);
icone!(
    CAM,
    r#"<path d="m16 13 5.2 3.5a.5.5 0 0 0 .8-.4V7.9a.5.5 0 0 0-.8-.4L16 11"/><rect x="2" y="6" width="14" height="12" rx="2"/>"#
);
icone!(
    LAPIS,
    r#"<path d="M21.2 6.8a2.8 2.8 0 0 0-4-4L3.8 16.2a2 2 0 0 0-.5.8l-1.3 4.4a.5.5 0 0 0 .6.6l4.4-1.3a2 2 0 0 0 .8-.5z"/>"#
);
icone!(
    ELO,
    r#"<path d="M10 13a5 5 0 0 0 7.54.54l3-3a5 5 0 0 0-7.07-7.07l-1.72 1.71"/><path d="M14 11a5 5 0 0 0-7.54-.54l-3 3a5 5 0 0 0 7.07 7.07l1.71-1.71"/>"#
);
// Os três abaixo não existem na web; mesmo traço, para o menu e a tela de entrada.
icone!(SETA, r#"<path d="m6 9 6 6 6-6"/>"#);
icone!(
    PORTA,
    r#"<path d="M15 3h4a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2h-4M10 17l5-5-5-5M15 12H3"/>"#
);
icone!(MAIS, r#"<path d="M12 5v14M5 12h14"/>"#);
icone!(CHECK, r#"<path d="M20 6 9 17l-5-5"/>"#);
// Novos ícones: detach (janela solta), reacoplar, fixar no topo (PiP), ajustes, grafo e olho.
icone!(
    SOLTAR,
    r#"<path d="M15 3h6v6M10 14 21 3M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6"/>"#
);
icone!(
    ACOPLAR,
    r#"<path d="M15 14v5a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h5M21 3l-7 7M14 5v5h5"/>"#
);
icone!(
    FIXAR,
    r#"<path d="M12 17v5M9 10.76a2 2 0 0 1-1.11 1.79l-1.78.9A2 2 0 0 0 5 15.24V16h14v-.76a2 2 0 0 0-1.11-1.79l-1.78-.9A2 2 0 0 1 15 10.76V7a1 1 0 0 1 1-1 2 2 0 0 0 0-4H8a2 2 0 0 0 0 4 1 1 0 0 1 1 1z"/>"#
);
icone!(
    AJUSTES,
    r#"<circle cx="12" cy="12" r="3"/><path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 0 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 0 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 0 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 0 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z"/>"#
);
icone!(
    GRAFO,
    r#"<circle cx="12" cy="12" r="3"/><circle cx="19" cy="5" r="2"/><circle cx="5" cy="19" r="2"/><circle cx="19" cy="19" r="2"/><path d="M14.2 9.8 17.5 6.5M9.8 14.2 6.5 17.5M14.2 14.2l3.3 3.3"/>"#
);
icone!(
    OLHO,
    r#"<path d="M2 12s3.5-7 10-7 10 7 10 7-3.5 7-10 7-10-7-10-7z"/><circle cx="12" cy="12" r="3"/>"#
);
icone!(
    OLHO_FECHADO,
    r#"<path d="M9.88 9.88a3 3 0 1 0 4.24 4.24M10.73 5.08A10.43 10.43 0 0 1 12 5c6.5 0 10 7 10 7a13.16 13.16 0 0 1-1.67 2.68M6.61 6.61A13.53 13.53 0 0 0 2 12s3.5 7 10 7a9.74 9.74 0 0 0 5.39-1.61M2 2l20 20"/>"#
);
icone!(
    GRADE,
    r#"<rect x="3" y="3" width="7" height="7" rx="1.5"/><rect x="14" y="3" width="7" height="7" rx="1.5"/><rect x="3" y="14" width="7" height="7" rx="1.5"/><rect x="14" y="14" width="7" height="7" rx="1.5"/>"#
);
// Troca de tela a quente, opacidade do PiP, moldura limpa e reações.
icone!(
    TROCAR,
    r#"<path d="m16 3 4 4-4 4"/><path d="M20 7H4"/><path d="m8 21-4-4 4-4"/><path d="M4 17h16"/>"#
);
icone!(
    OPACIDADE,
    r#"<path d="M12 2.69l5.66 5.66a8 8 0 1 1-11.31 0z"/>"#
);
icone!(
    MOLDURA,
    r#"<rect x="3" y="4" width="18" height="16" rx="2" stroke-dasharray="4 3"/>"#
);
icone!(
    FAISCA,
    r#"<path d="M12 3l2.2 5.8L20 11l-5.8 2.2L12 19l-2.2-5.8L4 11l5.8-2.2z"/>"#
);
icone!(
    BAIXAR,
    r#"<path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4M7 10l5 5 5-5M12 15V3"/>"#
);
// Controles da barra de título integrada (CSD).
icone!(MINIMIZAR, r#"<path d="M5 12h14"/>"#);
icone!(MAXIMIZAR, r#"<rect x="5" y="5" width="14" height="14" rx="2"/>"#);
// Ícones exclusivos das reações rápidas (além de FAISCA e CHECK).
icone!(
    FOGO,
    r#"<path d="M12 3q1 4 4 6.5t3 5.5a1 1 0 0 1-14 0 5 5 0 0 1 1-3 1 1 0 0 0 5 0c0-2-1.5-3-1.5-5q0-2 2.5-4"/>"#
);
icone!(
    RAIO,
    r#"<path d="M13 2 3 14h9l-1 8 10-12h-9l1-8z"/>"#
);
icone!(
    CORACAO,
    r#"<path d="M19 14c1.49-1.46 3-3.21 3-5.5A5.5 5.5 0 0 0 16.5 3c-1.76 0-3 .5-4.5 2-1.5-1.5-2.74-2-4.5-2A5.5 5.5 0 0 0 2 8.5c0 2.3 1.5 4.05 3 5.5l7 7Z"/>"#
);
