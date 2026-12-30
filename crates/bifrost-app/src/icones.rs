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
