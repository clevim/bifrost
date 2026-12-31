//! Escolha e configuração do codificador H.264.
//!
//! Ordem de preferência (o primeiro que **existe e inicializa** vence):
//!
//! 1. `vah264enc` / `vah264lpenc` — VA-API novo (plugin `va`, AMD/Intel no Mesa/iHD);
//! 2. `vaapih264enc` — VA-API antigo (gstreamer-vaapi);
//! 3. NVENC: `nvcudah264enc`, `nvh264enc` ou `nvautogpuh264enc` (veja abaixo);
//! 4. `qsvh264enc` — Intel Quick Sync (oneVPL);
//! 5. `amfh264enc` — AMD no Windows;
//! 6. `mfh264enc` — Media Foundation, o que o Windows tiver (GPU ou CPU);
//! 7. `x264enc` (`tune=zerolatency`) — CPU, reserva;
//! 8. `openh264enc` — CPU, a reserva do pacote do Windows (que não traz o x264).
//!
//! O nome do NVENC muda com a versão do GStreamer. Até a 1.24, `nvh264enc` é o
//! codificador antigo, que só conhece os presets velhos do NVENC; a NVIDIA tirou esses
//! presets do driver na série R550, então com driver novo ele não abre sessão. O
//! codificador novo (presets P1..P7) se chama `nvcudah264enc` na 1.24 e passou a se
//! chamar `nvh264enc` na 1.26. Por isso os três nomes são testados: o AppImage e o
//! Ubuntu 24.04 trazem a 1.24; o Arch e o CachyOS, a 1.26 ou mais nova.
//!
//! "Existe" = a fábrica do elemento está registrada. "Inicializa" = uma pipeline de teste
//! (`videotestsrc num-buffers=3 ! ... ! <codificador> ! fakesink`) chega ao fim sem erro:
//! o plugin `va` registra `vah264enc` mesmo quando o driver não sabe codificar, e o
//! `nvcodec` pode existir sem placa; só o teste pega isso.
//!
//! Configuração de baixa latência em todos: **sem B-frames**, **GOP longo**
//! (quadro-chave só a cada `gop` quadros ou quando pedido, ex.: PLI do navegador),
//! **CBR**, e `bitrate` em kbit/s mudável com a pipeline rodando.

use gst::prelude::*;
use gstreamer as gst;

/// Codificadores H.264 suportados.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Codificador {
    VaH264,
    VaH264Lp,
    VaapiH264,
    /// NVENC novo no GStreamer 1.24 (`nvcudah264enc`).
    NvCudaH264,
    /// `nvh264enc`: o NVENC novo a partir da 1.26; o antigo até a 1.24.
    NvH264,
    /// NVENC novo escolhendo a GPU sozinho (`nvautogpuh264enc`, 1.24).
    NvAutoGpuH264,
    QsvH264,
    /// AMD no Windows.
    AmfH264,
    /// Media Foundation (Windows).
    MfH264,
    X264,
    OpenH264,
}

impl Codificador {
    /// Todos, na ordem de preferência.
    pub const ORDEM: [Codificador; 11] = [
        Codificador::VaH264,
        Codificador::VaH264Lp,
        Codificador::VaapiH264,
        Codificador::NvCudaH264,
        Codificador::NvH264,
        Codificador::NvAutoGpuH264,
        Codificador::QsvH264,
        Codificador::AmfH264,
        Codificador::MfH264,
        Codificador::X264,
        Codificador::OpenH264,
    ];

    /// Nome da fábrica GStreamer.
    pub fn fabrica(self) -> &'static str {
        match self {
            Codificador::VaH264 => "vah264enc",
            Codificador::VaH264Lp => "vah264lpenc",
            Codificador::VaapiH264 => "vaapih264enc",
            Codificador::NvCudaH264 => "nvcudah264enc",
            Codificador::NvH264 => "nvh264enc",
            Codificador::NvAutoGpuH264 => "nvautogpuh264enc",
            Codificador::QsvH264 => "qsvh264enc",
            Codificador::AmfH264 => "amfh264enc",
            Codificador::MfH264 => "mfh264enc",
            Codificador::X264 => "x264enc",
            Codificador::OpenH264 => "openh264enc",
        }
    }

    /// Pelo nome da fábrica (ex.: vindo de `--codificador`).
    pub fn pelo_nome(nome: &str) -> Option<Self> {
        Self::ORDEM.into_iter().find(|c| c.fabrica() == nome)
    }

    /// É por hardware?
    pub fn hardware(self) -> bool {
        !matches!(self, Codificador::X264 | Codificador::OpenH264)
    }

    /// A conversão deste codificador aceita `memory:DMABuf` direto da fonte?
    /// Só `vapostproc` e `vaapipostproc` importam DMA-BUF; nos outros (`videoconvert`),
    /// pedir `video/x-raw` em memória comum evita falhas de negociação no PipeWire.
    pub fn aceita_dmabuf(self) -> bool {
        let existe = |f: &str| gst::ElementFactory::find(f).is_some();
        match self {
            Codificador::VaH264 | Codificador::VaH264Lp => existe("vapostproc"),
            Codificador::VaapiH264 => existe("vaapipostproc"),
            _ => false,
        }
    }

    /// Elementos entre a fonte de vídeo crua e o codificador (conversão de cor/memória).
    ///
    /// Nos VA a conversão é na GPU (`vapostproc`/`vaapipostproc`), que aceita DMA-BUF:
    /// com `pipewiresrc` o quadro vai da tela ao codificador sem passar pela CPU. Nos
    /// outros, `videoconvert` em memória comum (o `pipewiresrc` então negocia memória
    /// comum sozinho, porque ninguém depois dele aceita DMA-BUF).
    pub fn conversao(self) -> String {
        let existe = |f: &str| gst::ElementFactory::find(f).is_some();
        match self {
            Codificador::VaH264 | Codificador::VaH264Lp if existe("vapostproc") => {
                "vapostproc ! video/x-raw(memory:VAMemory),format=NV12,pixel-aspect-ratio=1/1"
                    .into()
            }
            Codificador::VaapiH264 if existe("vaapipostproc") => "vaapipostproc".into(),
            Codificador::X264 | Codificador::OpenH264 => {
                "videoconvert ! video/x-raw,format=I420,pixel-aspect-ratio=1/1".into()
            }
            _ => "videoconvert ! video/x-raw,format=NV12,pixel-aspect-ratio=1/1".into(),
        }
    }

    /// Propriedades a aplicar (nome, candidatos em ordem; o primeiro valor aceito fica).
    fn propriedades(self, kbps: u32, gop: u32) -> Vec<(&'static str, Vec<String>)> {
        let k = kbps.to_string();
        let g = gop.to_string();
        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        match self {
            Codificador::VaH264 | Codificador::VaH264Lp => vec![
                ("rate-control", v(&["cbr"])),
                ("bitrate", vec![k]),
                ("key-int-max", vec![g]),
                ("b-frames", v(&["0"])),
                ("ref-frames", v(&["1"])),
                ("target-usage", v(&["4", "6"])),
            ],
            Codificador::VaapiH264 => vec![
                ("rate-control", v(&["cbr"])),
                ("bitrate", vec![k]),
                ("keyframe-period", vec![g]),
                ("max-bframes", v(&["0"])),
                ("tune", v(&["low-power", "none"])),
            ],
            Codificador::NvCudaH264 | Codificador::NvH264 | Codificador::NvAutoGpuH264 => vec![
                // p4 (medium) + low-latency + two-pass-quarter + spatial-aq entregam texto
                // e cenas escuras muito mais nítidos sem adicionar latência de quadro.
                ("preset", v(&["p4", "p3", "low-latency-hq", "low-latency"])),
                ("tune", v(&["low-latency", "ultra-low-latency"])),
                ("rc-mode", v(&["cbr", "cbr-ld-hq"])),
                ("multi-pass", v(&["two-pass-quarter", "default"])),
                ("spatial-aq", v(&["true"])),
                ("aq-strength", v(&["8"])),
                ("repeat-sequence-header", v(&["true"])),
                ("bitrate", vec![k]),
                ("gop-size", vec![g]),
                ("bframes", v(&["0"])),
                ("zerolatency", v(&["true"])),
                ("rc-lookahead", v(&["0"])),
            ],
            Codificador::QsvH264 => vec![
                ("rate-control", v(&["cbr"])),
                ("bitrate", vec![k]),
                ("gop-size", vec![g]),
                ("b-frames", v(&["0"])),
                ("low-latency", v(&["true"])),
                ("target-usage", v(&["4", "7"])),
            ],
            Codificador::AmfH264 => vec![
                ("usage", v(&["low-latency", "ultra-low-latency"])),
                ("rate-control", v(&["cbr"])),
                ("bitrate", vec![k]),
                ("gop-size", vec![g]),
                ("b-frames", v(&["0"])),
            ],
            Codificador::MfH264 => vec![
                ("low-latency", v(&["true"])),
                ("rc-mode", v(&["cbr"])),
                ("bitrate", vec![k]),
                ("gop-size", vec![g]),
                ("bframes", v(&["0"])),
            ],
            Codificador::X264 => vec![
                ("tune", v(&["zerolatency"])),
                ("speed-preset", v(&["veryfast", "superfast"])),
                ("pass", v(&["cbr"])),
                ("bitrate", vec![k]),
                ("key-int-max", vec![g]),
                ("bframes", v(&["0"])),
                // Buffer do VBV curto (ms): taxa mais constante, menos picos na rede.
                ("vbv-buf-capacity", v(&["500"])),
            ],
            Codificador::OpenH264 => vec![
                ("usage-type", v(&["screen"])),
                ("complexity", v(&["low"])),
                ("rate-control", v(&["bitrate"])),
                ("bitrate", vec![self.na_unidade(kbps)]),
                ("gop-size", vec![g]),
            ],
        }
    }

    /// Cria o elemento já configurado.
    pub fn criar(self, kbps: u32, gop: u32) -> Result<gst::Element, gst::glib::BoolError> {
        let el = gst::ElementFactory::make(self.fabrica())
            .name("codificador")
            .build()?;
        self.configurar(&el, kbps, gop);
        Ok(el)
    }

    /// Aplica a configuração de baixa latência num elemento deste codificador.
    pub fn configurar(self, el: &gst::Element, kbps: u32, gop: u32) {
        for (prop, candidatos) in self.propriedades(kbps, gop) {
            if !candidatos.iter().any(|c| definir(el, prop, c)) && el.has_property(prop) {
                log::debug!("{}: nenhum valor aceito para {prop}", self.fabrica());
            }
        }
    }

    /// O valor da propriedade `bitrate`: kbit/s em todos, menos no OpenH264 (bit/s).
    fn na_unidade(self, kbps: u32) -> String {
        match self {
            Codificador::OpenH264 => (u64::from(kbps) * 1000).to_string(),
            _ => kbps.to_string(),
        }
    }

    /// Muda o bitrate (kbit/s) com a pipeline rodando.
    pub fn definir_bitrate(self, el: &gst::Element, kbps: u32) -> bool {
        definir(el, "bitrate", &self.na_unidade(kbps))
    }

    /// Testa se o codificador inicializa de verdade nesta máquina.
    pub fn testar(self) -> bool {
        if gst::ElementFactory::find(self.fabrica()).is_none() {
            return false;
        }
        let desc = format!(
            "videotestsrc num-buffers=3 ! video/x-raw,width=320,height=240,framerate=30/1 ! {} ! {} name=codificador ! fakesink",
            self.conversao(),
            self.fabrica()
        );
        let Ok(p) = gst::parse::launch(&desc) else {
            return false;
        };
        let Ok(p) = p.downcast::<gst::Pipeline>() else {
            return false;
        };
        if let Some(enc) = p.by_name("codificador") {
            self.configurar(&enc, 2000, 60);
        }
        let ok = rodar_ate_fim(&p, std::time::Duration::from_secs(8));
        let _ = p.set_state(gst::State::Null);
        ok
    }
}

/// Define uma propriedade a partir de texto, sem pânico: devolve `false` se a propriedade
/// não existe, não é gravável ou o valor não serve.
pub(crate) fn definir(el: &impl IsA<gst::glib::Object>, prop: &str, valor: &str) -> bool {
    use gst::glib;
    let Some(pspec) = el.find_property(prop) else {
        return false;
    };
    if !pspec.flags().contains(glib::ParamFlags::WRITABLE) {
        return false;
    }
    let Ok(v) = <glib::Value as gst::prelude::GstValueExt>::deserialize(valor, pspec.value_type())
    else {
        return false;
    };
    if !pspec.value_is_valid(&v) {
        return false;
    }
    el.set_property_from_value(prop, &v);
    true
}

/// Roda a pipeline até EOS (true) ou erro/tempo esgotado (false).
fn rodar_ate_fim(p: &gst::Pipeline, limite: std::time::Duration) -> bool {
    if p.set_state(gst::State::Playing).is_err() {
        return false;
    }
    let Some(bus) = p.bus() else { return false };
    bus.timed_pop_filtered(
        gst::ClockTime::from_nseconds(limite.as_nanos() as u64),
        &[gst::MessageType::Eos, gst::MessageType::Error],
    )
    .is_some_and(|msg| matches!(msg.view(), gst::MessageView::Eos(_)))
}

/// A fábrica do elemento está registrada no GStreamer?
pub fn existe(fabrica: &str) -> bool {
    gst::ElementFactory::find(fabrica).is_some()
}

/// Os codificadores que existem **e** inicializam aqui, na ordem de preferência.
pub fn detectar() -> Vec<Codificador> {
    Codificador::ORDEM
        .into_iter()
        .filter(|c| c.testar())
        .collect()
}

/// Escolhe o codificador: o pedido (se funcionar) ou o melhor disponível.
pub fn escolher(pedido: Option<Codificador>) -> Option<Codificador> {
    if let Some(c) = pedido {
        if c.testar() {
            return Some(c);
        }
        log::warn!(
            "codificador pedido {} não funciona aqui; escolhendo outro",
            c.fabrica()
        );
    }
    Codificador::ORDEM.into_iter().find(|c| {
        let ok = c.testar();
        log::info!(
            "codificador {}: {}",
            c.fabrica(),
            if ok { "funciona" } else { "não disponível" }
        );
        ok
    })
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn openh264_mede_em_bits_por_segundo() {
        if gst::init().is_err() || !existe("openh264enc") {
            eprintln!("sem openh264enc aqui; pulando");
            return;
        }
        let el = Codificador::OpenH264.criar(3000, 60).unwrap();
        assert_eq!(el.property::<u32>("bitrate"), 3_000_000);
        assert!(Codificador::OpenH264.definir_bitrate(&el, 8000));
        assert_eq!(el.property::<u32>("bitrate"), 8_000_000);
        assert!(Codificador::OpenH264.testar());
    }
}
