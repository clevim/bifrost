//! Partes comuns do envio por str0m, usadas pelo [`envio`](crate::envio) (prova 1) e
//! pelo [`transmissor`](crate::transmissor): relógio RTP da transmissão e escrita dos
//! quadros nas m-lines de um `Rtc`.

use std::time::{Duration, Instant};

use str0m::format::Codec;
use str0m::media::{Frequency, MediaKind, MediaTime, Mid, Pt};
use str0m::Rtc;

use crate::{h264, QuadroCodificado, TipoMidia};

/// Converte instante monotônico (ns) para `Instant`.
pub(crate) fn instante(pts_ns: u64, agora_mono: u64, agora: Instant) -> Instant {
    if pts_ns <= agora_mono {
        agora
            .checked_sub(Duration::from_nanos(agora_mono - pts_ns))
            .unwrap_or(agora)
    } else {
        agora + Duration::from_nanos(pts_ns - agora_mono)
    }
}

/// Escolhe o PT de H.264 que bate com o perfil do stream (66 = baseline, 77 = main,
/// 100 = high); se nenhum bater, qualquer um com packetization-mode=1.
pub(crate) fn escolher_pt_video(
    rtc: &mut Rtc,
    mid: Mid,
    perfil: Option<(u8, u8, u8)>,
) -> Option<Pt> {
    let w = rtc.writer(mid)?;
    let h264: Vec<_> = w
        .payload_params()
        .filter(|p| p.spec().codec == Codec::H264 && p.spec().format.packetization_mode == Some(1))
        .collect();
    let quer = perfil.map(|(p, _, _)| p);
    h264.iter()
        .find(|p| p.spec().format.profile_level_id.map(|id| (id >> 16) as u8) == quer)
        .or(h264.first())
        .map(|p| p.pt())
}

pub(crate) fn escolher_pt_audio(rtc: &mut Rtc, mid: Mid) -> Option<Pt> {
    let w = rtc.writer(mid)?;
    let pt = w
        .payload_params()
        .find(|p| p.spec().codec == Codec::Opus)
        .map(|p| p.pt());
    pt
}

/// Relógio da transmissão: a base RTP é o primeiro quadro de cada tipo, comum a
/// todos os clientes (quem entra depois começa num tempo RTP alto, o que é normal).
#[derive(Debug, Default)]
pub(crate) struct Relogio {
    base_video: Option<u64>,
    base_audio: Option<u64>,
    /// Perfil H.264 (do primeiro SPS visto).
    pub perfil_video: Option<(u8, u8, u8)>,
}

/// Tempos de um quadro já convertidos.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Tempos {
    pub rtp: MediaTime,
    pub wallclock: Instant,
}

impl Relogio {
    /// Converte o carimbo do quadro (e aprende o perfil H.264 no primeiro IDR).
    pub fn tempos(&mut self, q: &QuadroCodificado, agora: Instant, agora_mono: u64) -> Tempos {
        if q.tipo == TipoMidia::Video && q.chave && self.perfil_video.is_none() {
            self.perfil_video = h264::perfil(&q.dados);
        }
        let base = match q.tipo {
            TipoMidia::Video => *self.base_video.get_or_insert(q.pts_ns),
            _ => *self.base_audio.get_or_insert(q.pts_ns),
        };
        let rel = q.pts_ns.saturating_sub(base);
        let rtp = match q.tipo {
            TipoMidia::Video => MediaTime::from_90khz(rel * 9 / 100_000),
            _ => MediaTime::new(rel * 48 / 1_000_000, Frequency::FORTY_EIGHT_KHZ),
        };
        Tempos {
            rtp,
            wallclock: instante(q.pts_ns, agora_mono, agora),
        }
    }
}

/// As m-lines de um cliente e o estado da escrita nelas.
#[derive(Debug, Default)]
pub(crate) struct Faixas {
    pub video: Option<Mid>,
    pub audio: Option<Mid>,
    pub microfone: Option<Mid>,
    /// Já mandou um quadro-chave para este cliente?
    pub video_iniciado: bool,
    pt_video: Option<Pt>,
    pt_audio: Option<Pt>,
}

impl Faixas {
    /// `Event::MediaAdded`: vídeo, áudio (programas) e áudio (microfone), nessa ordem.
    pub fn midia_adicionada(&mut self, kind: MediaKind, mid: Mid) {
        match kind {
            MediaKind::Video if self.video.is_none() => self.video = Some(mid),
            MediaKind::Audio if self.audio.is_none() => self.audio = Some(mid),
            MediaKind::Audio if self.microfone.is_none() => self.microfone = Some(mid),
            _ => {}
        }
    }

    /// Escreve o quadro na m-line certa. O vídeo só começa num quadro-chave.
    /// Devolve `Err` só quando o str0m recusa a escrita.
    pub fn escrever(
        &mut self,
        rtc: &mut Rtc,
        q: &QuadroCodificado,
        t: Tempos,
        perfil: Option<(u8, u8, u8)>,
    ) -> Result<(), str0m::RtcError> {
        let (mid, pt) = match q.tipo {
            TipoMidia::Video => {
                if !self.video_iniciado {
                    if !q.chave {
                        return Ok(());
                    }
                    self.video_iniciado = true;
                }
                if self.pt_video.is_none() {
                    if let Some(m) = self.video {
                        self.pt_video = escolher_pt_video(rtc, m, perfil);
                    }
                }
                (self.video, self.pt_video)
            }
            TipoMidia::Audio | TipoMidia::Microfone => {
                let mid = if q.tipo == TipoMidia::Audio {
                    self.audio
                } else {
                    self.microfone
                };
                let pt = match (self.pt_audio, mid) {
                    (Some(p), _) => Some(p),
                    (None, Some(m)) => {
                        self.pt_audio = escolher_pt_audio(rtc, m);
                        self.pt_audio
                    }
                    _ => None,
                };
                (mid, pt)
            }
        };
        let (Some(mid), Some(pt)) = (mid, pt) else {
            return Ok(());
        };
        if let Some(w) = rtc.writer(mid) {
            w.write(pt, t.wallclock, t.rtp, q.dados.clone())?;
        }
        Ok(())
    }
}
