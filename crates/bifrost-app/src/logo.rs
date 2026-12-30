//! A logo do Bifröst desenhada a partir de `assets/logo.svg` (a mesma fonte da página
//! web), com a animação:
//!
//! - ao abrir: o olho e a íris aparecem, os raios da ponte sobem e se desenham de baixo
//!   para cima, e a estrela acende com um brilho curto (tudo em 1,1 s);
//! - ao entrar no ar, a íris pega o espectro da esquerda para a direita; ao sair, volta
//!   ao azul gelo;
//! - com "reduzir movimento", tudo já aparece no estado final.

use std::sync::LazyLock;
use std::time::Instant;

use iced::mouse;
use iced::widget::canvas::{self, path, Fill, Frame, Geometry, Gradient, Path};
use iced::{Color, Point, Rectangle, Renderer, Size, Theme};

use crate::movimento;
use crate::tema;

/// Largura e altura do viewBox da logo.
pub const LARGURA: f32 = 360.0;
pub const ALTURA: f32 = 241.0;

/// Duração total da abertura.
pub const DURACAO_ABERTURA: f32 = 1.1;
/// Duração da troca de cor da íris.
pub const DURACAO_AR: f32 = 0.7;

const SVG: &str = include_str!("../../../assets/logo.svg");

/// Íris em repouso: azul gelo (claro em cima, um pouco mais frio embaixo).
const GELO_A: Color = iced::color!(0xd4ecff);
const GELO_B: Color = iced::color!(0x8fd2ff);

#[derive(Debug, Clone, Copy)]
enum Seg {
    M(Point),
    L(Point),
    C(Point, Point, Point),
    Z,
}

#[derive(Debug, Clone)]
struct Camada {
    segs: Vec<Seg>,
    caixa: Rectangle,
}

#[derive(Debug)]
struct Partes {
    olho: Camada,
    iris: Camada,
    raios: Vec<Camada>,
    estrela: Camada,
}

static PARTES: LazyLock<Partes> = LazyLock::new(|| Partes {
    olho: camada("olho"),
    iris: camada("iris"),
    raios: vec![camada("raio-esq"), camada("raio-dir")],
    estrela: camada("estrela"),
});

/// O `d` do `<path id="...">` da logo.
fn dados_do_caminho(id: &str) -> &'static str {
    let marca = format!("id=\"{id}\"");
    let ini = SVG
        .find(&marca)
        .unwrap_or_else(|| panic!("logo.svg sem o caminho {id}"));
    let resto = &SVG[ini..];
    let d = resto.find(" d=\"").expect("caminho sem d") + 4;
    let fim = resto[d..].find('"').expect("d sem fim");
    &resto[d..d + fim]
}

fn camada(id: &str) -> Camada {
    let segs = analisar(dados_do_caminho(id));
    let mut min = Point::new(f32::MAX, f32::MAX);
    let mut max = Point::new(f32::MIN, f32::MIN);
    for s in &segs {
        let pts: &[Point] = match s {
            Seg::M(p) | Seg::L(p) => std::slice::from_ref(p),
            Seg::C(a, b, c) => &[*a, *b, *c][..],
            Seg::Z => &[],
        };
        // Pontos de controle ficam perto da curva o bastante para a caixa da animação.
        for p in pts.iter() {
            min.x = min.x.min(p.x);
            min.y = min.y.min(p.y);
            max.x = max.x.max(p.x);
            max.y = max.y.max(p.y);
        }
    }
    Camada {
        segs,
        caixa: Rectangle::new(min, Size::new(max.x - min.x, max.y - min.y)),
    }
}

/// Lê `M x y`, `L x y`, `C x1 y1 x2 y2 x y` e `Z` absolutos (é o que o `logo.svg` usa).
fn analisar(d: &str) -> Vec<Seg> {
    let mut segs = Vec::new();
    let mut numeros: Vec<f32> = Vec::new();
    let mut cmd = ' ';
    let mut num = String::new();
    let fechar = |cmd: char, numeros: &mut Vec<f32>, segs: &mut Vec<Seg>| {
        let p = |i: usize, n: &[f32]| Point::new(n[i], n[i + 1]);
        match cmd {
            'M' | 'L' => {
                for (k, c) in numeros.as_chunks::<2>().0.iter().enumerate() {
                    let pt = p(0, c);
                    segs.push(if cmd == 'M' && k == 0 {
                        Seg::M(pt)
                    } else {
                        Seg::L(pt)
                    });
                }
            }
            'C' => {
                for c in numeros.as_chunks::<6>().0 {
                    segs.push(Seg::C(p(0, c), p(2, c), p(4, c)));
                }
            }
            _ => {}
        }
        numeros.clear();
    };
    for ch in d.chars().chain(std::iter::once(' ')) {
        match ch {
            '0'..='9' | '.' => num.push(ch),
            '-' => {
                if !num.is_empty() {
                    numeros.push(num.parse().unwrap_or(0.0));
                    num.clear();
                }
                num.push('-');
            }
            _ => {
                if !num.is_empty() {
                    numeros.push(num.parse().unwrap_or(0.0));
                    num.clear();
                }
                if ch.is_ascii_alphabetic() {
                    fechar(cmd, &mut numeros, &mut segs);
                    cmd = ch.to_ascii_uppercase();
                    if cmd == 'Z' {
                        segs.push(Seg::Z);
                    }
                }
            }
        }
    }
    fechar(cmd, &mut numeros, &mut segs);
    segs
}

/// Transformação do viewBox para a área do canvas (cabe inteira, centralizada).
#[derive(Debug, Clone, Copy)]
struct Mapa {
    escala: f32,
    dx: f32,
    dy: f32,
}

impl Mapa {
    fn para(tamanho: Size) -> Self {
        let escala = (tamanho.width / LARGURA).min(tamanho.height / ALTURA);
        Self {
            escala,
            dx: (tamanho.width - LARGURA * escala) / 2.0,
            dy: (tamanho.height - ALTURA * escala) / 2.0,
        }
    }

    fn p(&self, p: Point) -> Point {
        Point::new(self.dx + p.x * self.escala, self.dy + p.y * self.escala)
    }

    fn r(&self, r: Rectangle) -> Rectangle {
        let a = self.p(r.position());
        Rectangle::new(a, Size::new(r.width * self.escala, r.height * self.escala))
    }
}

fn caminho(c: &Camada, m: &Mapa, centro: Point, escala: f32) -> Path {
    let t = |p: Point| {
        let q = Point::new(
            centro.x + (p.x - centro.x) * escala,
            centro.y + (p.y - centro.y) * escala,
        );
        m.p(q)
    };
    Path::new(|b: &mut path::Builder| {
        for s in &c.segs {
            match *s {
                Seg::M(p) => b.move_to(t(p)),
                Seg::L(p) => b.line_to(t(p)),
                Seg::C(a, bb, p) => b.bezier_curve_to(t(a), t(bb), t(p)),
                Seg::Z => b.close(),
            }
        }
    })
}

/// Estado da animação, calculado pelo app e passado ao desenhar.
#[derive(Debug, Clone, Copy)]
pub struct Logo {
    /// Quando a abertura começou (`None` = já pronta, sem animar).
    pub abertura: Option<Instant>,
    /// Quando o "no ar" mudou pela última vez, e para qual valor.
    pub ar: (Option<Instant>, bool),
    pub reduzir: bool,
    /// Cor do olho e dos raios.
    pub cor: Color,
}

impl Logo {
    /// Ainda há animação andando em `agora`?
    pub fn animando(&self, agora: Instant) -> bool {
        if self.reduzir {
            return false;
        }
        let abrindo = self
            .abertura
            .is_some_and(|t| movimento::decorrido(t, agora) < DURACAO_ABERTURA);
        let trocando = self
            .ar
            .0
            .is_some_and(|t| movimento::decorrido(t, agora) < DURACAO_AR);
        abrindo || trocando
    }

    /// Quanto do espectro a íris tem (0 = azul gelo, 1 = espectro inteiro).
    fn espectro(&self, agora: Instant) -> f32 {
        let (desde, no_ar) = self.ar;
        let p = match desde {
            Some(t) => movimento::progresso(t, agora, DURACAO_AR, self.reduzir),
            None => 1.0,
        };
        if no_ar {
            p
        } else {
            1.0 - p
        }
    }

    pub fn desenhar(&self, frame: &mut Frame, agora: Instant) {
        let m = Mapa::para(frame.size());
        let partes = &*PARTES;
        let t = match self.abertura {
            Some(t0) if !self.reduzir => movimento::decorrido(t0, agora),
            _ => 10.0,
        };
        let fase = |ini: f32, dur: f32| movimento::sai(((t - ini) / dur).clamp(0.0, 1.0));

        // olho: aparece e assenta (de 96 % para 100 %)
        let olho = fase(0.0, 0.45);
        if olho > 0.0 {
            let c = partes.olho.caixa.center();
            frame.fill(
                &caminho(&partes.olho, &m, c, 0.96 + 0.04 * olho),
                tema::alfa(self.cor, olho),
            );
        }

        // íris: aparece e pega a cor (gelo ou espectro)
        let iris = fase(0.08, 0.45);
        if iris > 0.0 {
            let caixa = m.r(partes.iris.caixa);
            let e = self.espectro(agora);
            let mut g = canvas::gradient::Linear::new(
                Point::new(caixa.x, caixa.y),
                Point::new(caixa.x + caixa.width, caixa.y + caixa.height * 0.35),
            );
            for (o, cor) in tema::ESPECTRO {
                // a onda de cor anda da esquerda para a direita
                let k = (e * 1.5 - o * 0.5).clamp(0.0, 1.0);
                let gelo = tema::misturar(GELO_A, GELO_B, o);
                g = g.add_stop(o, tema::alfa(tema::misturar(gelo, cor, k), iris));
            }
            let c = partes.iris.caixa.center();
            frame.fill(
                &caminho(&partes.iris, &m, c, 0.92 + 0.08 * iris),
                Fill {
                    style: canvas::Style::Gradient(Gradient::Linear(g)),
                    ..Fill::default()
                },
            );
        }

        // raios: sobem de baixo, o esquerdo um pouco antes do direito
        for (i, raio) in partes.raios.iter().enumerate() {
            let p = fase(0.18 + 0.06 * i as f32, 0.62);
            if p <= 0.0 {
                continue;
            }
            let caixa = m.r(raio.caixa);
            let alto = caixa.height * p;
            let recorte = Rectangle::new(
                Point::new(caixa.x - 2.0, caixa.y + caixa.height - alto),
                Size::new(caixa.width + 4.0, alto + 2.0),
            );
            let c = raio.caixa.center();
            let path = caminho(raio, &m, c, 1.0);
            let cor = self.cor;
            if p >= 1.0 {
                frame.fill(&path, cor);
            } else {
                frame.with_clip(recorte, |f| f.fill(&path, cor));
                // a ponta que sobe brilha um pouco
                let ponta = Rectangle::new(
                    Point::new(recorte.x, recorte.y),
                    Size::new(recorte.width, (3.0 * m.escala).min(recorte.height)),
                );
                frame.with_clip(ponta, |f| f.fill(&path, tema::alfa(Color::WHITE, 0.9)));
            }
        }

        // estrela: acende com um brilho curto
        let acende = fase(0.62, 0.3);
        if acende > 0.0 {
            let c = partes.estrela.caixa.center();
            let brilho = if t < 10.0 {
                // sobe e desce uma vez só (0 → 1 → 0 em ~0,45 s)
                let x = ((t - 0.62) / 0.45).clamp(0.0, 1.0);
                (x * std::f32::consts::PI).sin()
            } else {
                0.0
            };
            if brilho > 0.01 {
                let centro = m.p(c);
                let base = partes.estrela.caixa.width.max(partes.estrela.caixa.height) * m.escala;
                for k in 0..6 {
                    let r = base * (0.5 + k as f32 * 0.32) * (0.6 + 0.6 * brilho);
                    frame.fill(
                        &Path::circle(centro, r),
                        tema::alfa(GELO_A, 0.07 * brilho * (1.0 - k as f32 / 6.0)),
                    );
                }
            }
            let escala = 0.4 + 0.6 * acende + 0.22 * brilho;
            frame.fill(
                &caminho(&partes.estrela, &m, c, escala),
                tema::alfa(tema::misturar(self.cor, Color::WHITE, brilho), acende),
            );
        }
    }
}

/// Canvas com a logo (cabeçalho, tela de entrada).
#[derive(Debug, Clone, Copy)]
pub struct LogoCanvas {
    pub logo: Logo,
    pub agora: Instant,
}

impl<M> canvas::Program<M> for LogoCanvas {
    type State = ();

    fn draw(
        &self,
        _: &(),
        renderer: &Renderer,
        _: &Theme,
        limites: Rectangle,
        _: mouse::Cursor,
    ) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, limites.size());
        // Desenha em `Instant::now()` quando anima (o canvas é redesenhado a cada quadro);
        // `agora` só serve de reserva para quem desenha fora de animação.
        let agora = if self.logo.animando(self.agora) {
            Instant::now()
        } else {
            self.agora
        };
        self.logo.desenhar(&mut frame, agora);
        vec![frame.into_geometry()]
    }
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn camadas_lidas_do_svg() {
        let p = &*PARTES;
        assert!(p.olho.segs.len() > 10);
        assert!(p.iris.segs.len() > 5);
        assert_eq!(p.raios.len(), 2);
        assert!(p.estrela.segs.len() >= 4);
        // a estrela fica no meio, em cima da ponte
        let c = p.estrela.caixa.center();
        assert!((c.x - LARGURA / 2.0).abs() < 12.0, "{c:?}");
        assert!(p.raios[0].caixa.y > c.y);
        // tudo dentro do viewBox
        for cam in [&p.olho, &p.iris, &p.estrela, &p.raios[0], &p.raios[1]] {
            let r = cam.caixa;
            assert!(
                r.x >= 0.0 && r.y >= 0.0 && r.x + r.width <= LARGURA && r.y + r.height <= ALTURA,
                "{r:?}"
            );
        }
    }

    #[test]
    fn analisador() {
        let s = analisar("M1 2L3-4C5 6 7 8 9 10Z");
        assert!(matches!(s[0], Seg::M(p) if p == Point::new(1.0, 2.0)));
        assert!(matches!(s[1], Seg::L(p) if p == Point::new(3.0, -4.0)));
        assert!(matches!(s[2], Seg::C(_, _, p) if p == Point::new(9.0, 10.0)));
        assert!(matches!(s[3], Seg::Z));
    }
}
