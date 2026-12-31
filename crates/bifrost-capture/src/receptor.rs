//! Receptor nativo de quadros do PipeWire (sem GStreamer).
//!
//! Conecta um stream de vídeo ao nó do portal pelo remote (fd) que o portal abriu e
//! chama o callback **a cada buffer que o PipeWire entrega** — nunca por timer (ver a
//! documentação do crate). Negocia, em ordem de preferência:
//!
//! 1. **DMA-BUF** com modificador (`LINEAR` e "implícito" por padrão, ou a lista que o
//!    codificador suporta): o quadro fica na GPU e quem codifica importa o fd direto;
//! 2. **memória comum** (memfd / ponteiro) como reserva: o callback recebe os bytes.
//!
//! Também pede as metadatas `Header` (sequência, quadro corrompido) e `VideoDamage`
//! (o que mudou), para quem codifica pular quadros sem mudança.
//!
//! Limitação: a negociação de modificadores aqui é a simples (o produtor fixa um da
//! lista). A pipeline principal (`bifrost-media`) usa o `pipewiresrc` do GStreamer, que
//! negocia a lista completa de modificadores do VA-API.

use std::os::fd::OwnedFd;
use std::thread::JoinHandle;

use pipewire as pw;
use pw::properties::properties;
use pw::spa;
use spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use spa::param::video::{VideoFormat, VideoInfoRaw};
use spa::param::ParamType;
use spa::pod::{ChoiceValue, Object, Pod, Property, PropertyFlags, Value};
use spa::utils::{Choice, ChoiceEnum, ChoiceFlags, Fraction, Id, Rectangle, SpaTypes};

use crate::{
    agora_ns, DadosQuadro, Dano, Erro, FontePipeWire, FormatoPixel, PlanoDmaBuf, Quadro, Retangulo,
};

/// `DRM_FORMAT_MOD_LINEAR`.
pub const MOD_LINEAR: u64 = 0;
/// `DRM_FORMAT_MOD_INVALID` (= modificador implícito do driver).
pub const MOD_IMPLICITO: u64 = 0x00ff_ffff_ffff_ffff;

/// Opções do receptor.
#[derive(Debug, Clone)]
pub struct OpcoesReceptor {
    /// Aceitar DMA-BUF (sem cópia). `false` = só memória comum.
    pub dmabuf: bool,
    /// Modificadores DRM aceitos, em ordem de preferência.
    pub modificadores: Vec<u64>,
}

impl Default for OpcoesReceptor {
    fn default() -> Self {
        Self {
            dmabuf: true,
            modificadores: vec![MOD_LINEAR, MOD_IMPLICITO],
        }
    }
}

/// Receptor em andamento. Soltar = parar (o callback não é mais chamado depois disso).
pub struct Receptor {
    tx: pw::channel::Sender<()>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Receptor {
    fn drop(&mut self) {
        let _ = self.tx.send(());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn erro_pw(e: impl std::fmt::Display) -> Erro {
    Erro::PipeWire(e.to_string())
}

fn serializar(obj: Object) -> Result<Vec<u8>, Erro> {
    Ok(spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &Value::Object(obj),
    )
    .map_err(|e| Erro::PipeWire(format!("{e:?}")))?
    .0
    .into_inner())
}

fn formatos() -> Value {
    let lista = [
        VideoFormat::BGRx,
        VideoFormat::BGRA,
        VideoFormat::RGBx,
        VideoFormat::RGBA,
    ];
    Value::Choice(ChoiceValue::Id(Choice(
        ChoiceFlags::empty(),
        ChoiceEnum::Enum {
            default: Id(lista[0].as_raw()),
            alternatives: lista.iter().map(|f| Id(f.as_raw())).collect(),
        },
    )))
}

/// Um `EnumFormat`: com modificador (DMA-BUF) ou sem (memória).
fn pod_formato(modificadores: Option<&[u64]>) -> Result<Vec<u8>, Erro> {
    let mut props = vec![
        Property::new(
            FormatProperties::MediaType.as_raw(),
            Value::Id(Id(MediaType::Video.as_raw())),
        ),
        Property::new(
            FormatProperties::MediaSubtype.as_raw(),
            Value::Id(Id(MediaSubtype::Raw.as_raw())),
        ),
        Property::new(FormatProperties::VideoFormat.as_raw(), formatos()),
    ];
    if let Some(mods) = modificadores.filter(|m| !m.is_empty()) {
        props.push(Property {
            key: FormatProperties::VideoModifier.as_raw(),
            flags: PropertyFlags::MANDATORY,
            value: Value::Choice(ChoiceValue::Long(Choice(
                ChoiceFlags::empty(),
                ChoiceEnum::Enum {
                    default: mods[0] as i64,
                    alternatives: mods.iter().map(|m| *m as i64).collect(),
                },
            ))),
        });
    }
    props.push(Property::new(
        FormatProperties::VideoSize.as_raw(),
        Value::Choice(ChoiceValue::Rectangle(Choice(
            ChoiceFlags::empty(),
            ChoiceEnum::Range {
                default: Rectangle {
                    width: 1920,
                    height: 1080,
                },
                min: Rectangle {
                    width: 1,
                    height: 1,
                },
                max: Rectangle {
                    width: 8192,
                    height: 8192,
                },
            },
        ))),
    ));
    props.push(Property::new(
        FormatProperties::VideoFramerate.as_raw(),
        Value::Choice(ChoiceValue::Fraction(Choice(
            ChoiceFlags::empty(),
            ChoiceEnum::Range {
                default: Fraction { num: 60, denom: 1 },
                min: Fraction { num: 0, denom: 1 },
                max: Fraction {
                    num: 1000,
                    denom: 1,
                },
            },
        ))),
    ));
    serializar(Object {
        type_: SpaTypes::ObjectParamFormat.as_raw(),
        id: ParamType::EnumFormat.as_raw(),
        properties: props,
    })
}

/// `Buffers` + metadatas `Header` e `VideoDamage`, depois que o formato fixou.
fn pods_buffers(dmabuf: bool) -> Result<Vec<Vec<u8>>, Erro> {
    let tipos: i32 = if dmabuf {
        1 << spa::sys::SPA_DATA_DmaBuf
    } else {
        (1 << spa::sys::SPA_DATA_MemFd) | (1 << spa::sys::SPA_DATA_MemPtr)
    };
    let buffers = Object {
        type_: SpaTypes::ObjectParamBuffers.as_raw(),
        id: ParamType::Buffers.as_raw(),
        properties: vec![
            Property::new(
                spa::sys::SPA_PARAM_BUFFERS_buffers,
                Value::Choice(ChoiceValue::Int(Choice(
                    ChoiceFlags::empty(),
                    // Mínimo 1, como o `pipewiresrc` desde a 1.4.4: o KWin 6 oferece de 2 a
                    // 4 e o PipeWire ≥ 1.5.81 recusa interseção vazia ("error alloc
                    // buffers: Invalid argument"). O padrão 8 cai para o do produtor.
                    ChoiceEnum::Range {
                        default: 8,
                        min: 1,
                        max: 16,
                    },
                ))),
            ),
            Property::new(
                spa::sys::SPA_PARAM_BUFFERS_dataType,
                Value::Choice(ChoiceValue::Int(Choice(
                    ChoiceFlags::empty(),
                    ChoiceEnum::Flags {
                        default: tipos,
                        flags: vec![tipos],
                    },
                ))),
            ),
        ],
    };
    let cabecalho = Object {
        type_: SpaTypes::ObjectParamMeta.as_raw(),
        id: ParamType::Meta.as_raw(),
        properties: vec![
            Property::new(
                spa::sys::SPA_PARAM_META_type,
                Value::Id(Id(spa::sys::SPA_META_Header)),
            ),
            Property::new(
                spa::sys::SPA_PARAM_META_size,
                Value::Int(std::mem::size_of::<spa::sys::spa_meta_header>() as i32),
            ),
        ],
    };
    let regiao = std::mem::size_of::<spa::sys::spa_meta_region>() as i32;
    let dano = Object {
        type_: SpaTypes::ObjectParamMeta.as_raw(),
        id: ParamType::Meta.as_raw(),
        properties: vec![
            Property::new(
                spa::sys::SPA_PARAM_META_type,
                Value::Id(Id(spa::sys::SPA_META_VideoDamage)),
            ),
            Property::new(
                spa::sys::SPA_PARAM_META_size,
                Value::Choice(ChoiceValue::Int(Choice(
                    ChoiceFlags::empty(),
                    ChoiceEnum::Range {
                        default: regiao * 16,
                        min: regiao,
                        max: regiao * 16,
                    },
                ))),
            ),
        ],
    };
    [buffers, cabecalho, dano]
        .into_iter()
        .map(serializar)
        .collect()
}

fn formato_pixel(f: VideoFormat) -> FormatoPixel {
    match f {
        VideoFormat::BGRx => FormatoPixel::Bgrx,
        VideoFormat::BGRA => FormatoPixel::Bgra,
        VideoFormat::RGBx => FormatoPixel::Rgbx,
        VideoFormat::RGBA => FormatoPixel::Rgba,
        VideoFormat::NV12 => FormatoPixel::Nv12,
        outro => FormatoPixel::Outro(outro.as_raw()),
    }
}

struct Dados<F> {
    info: VideoInfoRaw,
    dmabuf: bool,
    pronto: bool,
    cb: F,
}

impl Receptor {
    /// Começa a receber quadros da fonte. `ao_quadro` roda na thread do PipeWire, uma vez
    /// por quadro entregue; deve ser rápido (importar/copiar e voltar).
    pub fn iniciar<F>(fonte: &FontePipeWire, op: OpcoesReceptor, ao_quadro: F) -> Result<Self, Erro>
    where
        F: FnMut(Quadro<'_>) + Send + 'static,
    {
        let fd = fonte.duplicar_fd()?;
        let no = fonte.no;
        let (tx, rx) = pw::channel::channel::<()>();
        let (pronto_tx, pronto_rx) = std::sync::mpsc::channel::<Result<(), Erro>>();
        let thread = std::thread::Builder::new()
            .name("bifrost-captura-pw".into())
            .spawn(move || {
                if let Err(e) = rodar(fd, no, op, ao_quadro, rx, &pronto_tx) {
                    let _ = pronto_tx.send(Err(e));
                }
            })?;
        match pronto_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                tx,
                thread: Some(thread),
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = thread.join();
                Err(Erro::PipeWire("a thread do receptor terminou".into()))
            }
        }
    }
}

fn rodar<F>(
    fd: OwnedFd,
    no: u32,
    op: OpcoesReceptor,
    cb: F,
    parar: pw::channel::Receiver<()>,
    pronto: &std::sync::mpsc::Sender<Result<(), Erro>>,
) -> Result<(), Erro>
where
    F: FnMut(Quadro<'_>) + 'static,
{
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(erro_pw)?;
    let context = pw::context::ContextRc::new(&mainloop, None).map_err(erro_pw)?;
    let core = context.connect_fd_rc(fd, None).map_err(erro_pw)?;

    let stream = pw::stream::StreamRc::new(
        core.clone(),
        "bifrost-tela",
        properties! {
            "media.type" => "Video",
            "media.category" => "Capture",
            "media.role" => "Screen",
            "node.name" => "bifrost-captura-video",
        },
    )
    .map_err(erro_pw)?;

    let dados = Dados {
        info: VideoInfoRaw::default(),
        dmabuf: false,
        pronto: false,
        cb,
    };
    let _ouvinte = stream
        .add_local_listener_with_user_data(dados)
        .state_changed(|_, _, _antes, agora| log::debug!("stream de vídeo: {agora:?}"))
        .param_changed(|s, d, id, param| {
            let Some(param) = param else { return };
            if id != ParamType::Format.as_raw() {
                return;
            }
            if d.info.parse(param).is_err() {
                return;
            }
            d.dmabuf = d
                .info
                .flags()
                .contains(spa::param::video::VideoFlags::MODIFIER);
            log::info!(
                "vídeo negociado: {}x{} {:?} {} (modificador {:#x})",
                d.info.size().width,
                d.info.size().height,
                d.info.format(),
                if d.dmabuf { "DMA-BUF" } else { "memória" },
                d.info.modifier()
            );
            match pods_buffers(d.dmabuf) {
                Ok(bytes) => {
                    let mut pods: Vec<&Pod> =
                        bytes.iter().filter_map(|b| Pod::from_bytes(b)).collect();
                    if let Err(e) = s.update_params(&mut pods) {
                        log::warn!("update_params falhou: {e}");
                    }
                    d.pronto = true;
                }
                Err(e) => log::warn!("{e}"),
            }
        })
        .process(|s, d| {
            let ts_ns = agora_ns();
            // Pega o buffer mais novo e devolve os mais velhos (sem fila acumulando atraso).
            let Some(mut buf) = s.dequeue_buffer() else {
                return;
            };
            if !d.pronto {
                return;
            }
            let cabecalho = buf.find_meta::<spa::buffer::meta::MetaHeader>();
            if cabecalho.is_some_and(|h| {
                h.flags()
                    .contains(spa::buffer::meta::MetaHeaderFlags::CORRUPTED)
            }) {
                return;
            }
            let seq = cabecalho.map(|h| h.seq());
            let dano = match buf.find_meta::<spa::buffer::meta::MetaVideoDamage>() {
                None => Dano::Desconhecido,
                Some(m) => {
                    let r: Vec<Retangulo> = m
                        .iter()
                        .map(|r| Retangulo {
                            x: r.position().x,
                            y: r.position().y,
                            largura: r.size().width,
                            altura: r.size().height,
                        })
                        .collect();
                    if r.is_empty() {
                        Dano::Nenhum
                    } else {
                        Dano::Regioes(r)
                    }
                }
            };
            let largura = d.info.size().width;
            let altura = d.info.size().height;
            let formato = formato_pixel(d.info.format());
            let modificador = d.info.modifier();
            let datas = buf.datas_mut();
            let Some(primeiro) = datas.first() else {
                return;
            };
            if primeiro
                .chunk()
                .flags()
                .contains(spa::buffer::ChunkFlags::CORRUPTED)
            {
                return;
            }
            let dados = if primeiro.type_() == spa::buffer::DataType::DmaBuf {
                let planos = datas
                    .iter()
                    .map(|p| PlanoDmaBuf {
                        fd: p.fd() as std::os::fd::RawFd,
                        offset: p.chunk().offset(),
                        stride: p.chunk().stride(),
                    })
                    .collect();
                DadosQuadro::DmaBuf {
                    planos,
                    modificador,
                }
            } else {
                let p = &mut datas[0];
                let (off, tam, stride) = (
                    p.chunk().offset() as usize,
                    p.chunk().size() as usize,
                    p.chunk().stride(),
                );
                if tam == 0 {
                    // Só metadata (ex.: cursor em separado): nada para codificar.
                    return;
                }
                let Some(bytes) = p.data() else { return };
                let fim = (off + tam).min(bytes.len());
                DadosQuadro::Memoria {
                    bytes: &bytes[off.min(fim)..fim],
                    stride,
                }
            };
            (d.cb)(Quadro {
                ts_ns,
                seq,
                largura,
                altura,
                formato,
                dano,
                dados,
            });
        })
        .register()
        .map_err(erro_pw)?;

    let mut bytes = Vec::new();
    if op.dmabuf {
        bytes.push(pod_formato(Some(&op.modificadores))?);
    }
    bytes.push(pod_formato(None)?);
    let mut pods: Vec<&Pod> = bytes.iter().filter_map(|b| Pod::from_bytes(b)).collect();
    stream
        .connect(
            spa::utils::Direction::Input,
            Some(no),
            pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
            &mut pods,
        )
        .map_err(erro_pw)?;

    let ml = mainloop.clone();
    let _parar = parar.attach(mainloop.loop_(), move |()| ml.quit());
    let _ = pronto.send(Ok(()));
    mainloop.run();
    let _ = stream.disconnect();
    Ok(())
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn pods_serializam() {
        assert!(
            Pod::from_bytes(&pod_formato(Some(&[MOD_LINEAR, MOD_IMPLICITO])).unwrap()).is_some()
        );
        assert!(Pod::from_bytes(&pod_formato(None).unwrap()).is_some());
        for b in pods_buffers(true)
            .unwrap()
            .iter()
            .chain(pods_buffers(false).unwrap().iter())
        {
            assert!(Pod::from_bytes(b).is_some());
        }
    }
}
