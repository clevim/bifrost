//! Codificação H.264 com Media Foundation.
//!
//! Caminho principal (hardware, sem passar pela CPU):
//!
//! ```text
//! Quadro BGRA (ID3D11Texture2D)
//!   └─ ID3D11VideoProcessor (conversor da própria GPU) ─→ textura NV12 do alocador do MF
//!        └─ IMFSample (buffer DXGI) ─→ IMFTransform encoder de hardware ─→ H.264 Annex-B
//! ```
//!
//! - O encoder é achado com `MFTEnum2`/`MFTEnumEx` (`MFT_ENUM_FLAG_HARDWARE`), filtrando pela
//!   placa da [`Gpu`] (LUID) para que, em notebook com duas placas, o encoder seja da mesma
//!   placa que tem a textura.
//! - Encoders de hardware são MFTs assíncronos: precisam de `MF_TRANSFORM_ASYNC_UNLOCK` e
//!   trabalham por eventos (`METransformNeedInput` / `METransformHaveOutput`).
//! - `IMFDXGIDeviceManager` entrega o nosso dispositivo D3D11 ao encoder
//!   (`MFT_MESSAGE_SET_D3D_MANAGER`), e `IMFVideoSampleAllocatorEx` cria as texturas NV12 que o
//!   encoder aceita e recicla sozinho quando o encoder termina de usá-las.
//! - Baixa latência: `CODECAPI_AVLowLatencyMode`, 0 quadros B, CBR, quadro-chave sob pedido
//!   (`CODECAPI_AVEncVideoForceKeyFrame`) e bitrate ajustável em pleno fluxo.
//!
//! Reserva (software): o "H264 Encoder MFT" da Microsoft, síncrono, que só aceita NV12 na
//! memória. Aí a conversão continua na GPU, mas o NV12 é copiado para a CPU (textura
//! staging + Map). É mais lento e só serve para não ficar sem vídeo.

use std::mem::ManuallyDrop;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{LUID, RECT};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_VIDEO_COLOR_YCbCrA, ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoContext1,
    ID3D11VideoDevice, ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator,
    ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView, D3D11_BIND_RENDER_TARGET,
    D3D11_CPU_ACCESS_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_TEX2D_ARRAY_VPOV,
    D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_STAGING, D3D11_VIDEO_COLOR, D3D11_VIDEO_COLOR_0,
    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_OPTIMAL_SPEED, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2DARRAY,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
    DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Media::MediaFoundation::{
    eAVEncCommonRateControlMode_CBR, eAVEncH264VProfile_Base, eAVEncH264VProfile_ConstrainedBase,
    eAVEncH264VProfile_High, eAVEncH264VProfile_Main, CODECAPI_AVEncCommonMeanBitRate,
    CODECAPI_AVEncCommonRateControlMode, CODECAPI_AVEncMPVDefaultBPictureCount,
    CODECAPI_AVEncMPVGOPSize, CODECAPI_AVEncVideoForceKeyFrame, CODECAPI_AVLowLatencyMode,
    ICodecAPI, IMFActivate, IMFAttributes, IMFDXGIBuffer, IMFDXGIDeviceManager,
    IMFMediaEventGenerator, IMFMediaType, IMFSample, IMFShutdown, IMFTransform,
    IMFVideoSampleAllocatorEx, METransformHaveOutput, METransformNeedInput, MFCreateAttributes,
    MFCreateDXGIDeviceManager, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
    MFCreateVideoSampleAllocatorEx, MFMediaType_Video, MFNominalRange_16_235,
    MFSampleExtension_CleanPoint, MFShutdown, MFStartup, MFTEnum2, MFTEnumEx,
    MFT_FRIENDLY_NAME_Attribute, MFVideoFormat_H264, MFVideoFormat_NV12,
    MFVideoInterlace_Progressive, MFVideoPrimaries_BT709, MFVideoTransFunc_709,
    MFVideoTransferMatrix_BT709, MFSTARTUP_NOSOCKET, MFT_CATEGORY_VIDEO_ENCODER,
    MFT_ENUM_ADAPTER_LUID, MFT_ENUM_FLAG, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_ENUM_FLAG_SYNCMFT, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_END_OF_STREAM,
    MFT_MESSAGE_NOTIFY_END_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MF_EVENT_FLAG_NO_WAIT,
    MF_E_NOTACCEPTING, MF_E_NO_EVENTS_AVAILABLE, MF_E_SAMPLEALLOCATOR_EMPTY,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_LOW_LATENCY,
    MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_MPEG2_PROFILE, MF_MT_MPEG_SEQUENCE_HEADER, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE,
    MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_VIDEO_PRIMARIES, MF_MT_YUV_MATRIX,
    MF_SA_D3D11_AWARE, MF_SA_D3D11_BINDFLAGS, MF_SA_D3D11_USAGE, MF_TRANSFORM_ASYNC,
    MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::VARIANT;
use windows_core::{Interface, GUID};

use crate::annexb;
use crate::com::{erro, garantir_mta, pwstr_para_string, Contexto, Erro, Resultado};
use crate::gpu::Gpu;
use crate::tela::Quadro;

/// Perfil H.264. Para quem assiste pelo navegador (WebRTC), o base restrito é o que todo
/// navegador decodifica, inclusive por hardware em celular.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PerfilH264 {
    /// Constrained Baseline (42e0xx).
    BaseRestrito,
    /// Main (4d00xx).
    Principal,
    /// High (6400xx).
    Alto,
}

/// Que tipo de encoder ficou em uso.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TipoEncoder {
    /// Encoder da placa de vídeo (NVENC, Quick Sync, AMF...), sem passar pela CPU.
    Hardware,
    /// Encoder de software da Microsoft (reserva).
    Software,
}

/// Configuração do encoder.
#[derive(Clone, Debug)]
pub struct ConfigCodificador {
    /// Tamanho de saída (arredondado para par). Quadros de outro tamanho são escalados
    /// mantendo a proporção, com faixas pretas.
    pub largura: u32,
    pub altura: u32,
    /// Quadros por segundo nominais (o encoder usa para o controle de bitrate).
    pub fps: u32,
    /// Bitrate alvo em bits por segundo (CBR).
    pub bitrate: u32,
    /// Quadro-chave a cada N quadros; 0 = só quando pedirem ([`Codificador::pedir_quadro_chave`]).
    pub intervalo_chave: u32,
    pub perfil: PerfilH264,
    /// Pular o encoder de hardware (para teste ou quando o driver dá problema).
    pub forcar_software: bool,
}

impl Default for ConfigCodificador {
    fn default() -> Self {
        Self {
            largura: 1920,
            altura: 1080,
            fps: 60,
            bitrate: 8_000_000,
            intervalo_chave: 0,
            perfil: PerfilH264::BaseRestrito,
            forcar_software: false,
        }
    }
}

/// Mantém o Media Foundation iniciado (MFStartup/MFShutdown são contados por referência).
struct MfVivo;

impl MfVivo {
    fn iniciar() -> Resultado<Self> {
        // SEGURANÇA: MFStartup não tem pré-condições além de COM iniciado (garantir_mta).
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }.ctx("MFStartup")?;
        Ok(MfVivo)
    }
}

impl Drop for MfVivo {
    fn drop(&mut self) {
        // SEGURANÇA: pareado com o MFStartup bem-sucedido.
        let _ = unsafe { MFShutdown() };
    }
}

/// Texturas para o caminho de software (NV12 na GPU + cópia legível pela CPU).
struct SaidaCpu {
    nv12: ID3D11Texture2D,
    staging: ID3D11Texture2D,
}

enum Evento {
    PediuEntrada,
    DeuSaida,
    Outro,
    Nenhum,
}

enum Puxou {
    Saiu,
    PrecisaEntrada,
    MudouFormato,
}

/// Encoder H.264 de baixa latência.
///
/// Use sempre da mesma thread de trabalho (não da thread da interface se ela for STA).
pub struct Codificador {
    config: ConfigCodificador,
    tipo: TipoEncoder,
    nome: String,
    mft: IMFTransform,
    eventos: Option<IMFMediaEventGenerator>,
    codec: Option<ICodecAPI>,
    alocador: Option<IMFVideoSampleAllocatorEx>,
    /// Mantido vivo enquanto o encoder usa o dispositivo.
    _gerente: Option<IMFDXGIDeviceManager>,
    ativador: Option<IMFActivate>,
    conversor: Conversor,
    cpu: Option<SaidaCpu>,
    fornece_amostras: bool,
    tam_saida: u32,
    pedidos_entrada: u32,
    cabecalho: Vec<u8>,
    pedir_chave: bool,
    ultima_tinha_chave: bool,
    primeiro_tempo: Option<i64>,
    ultimo_tempo: i64,
    gpu: Gpu,
    recusas: Vec<String>,
    // Por último: o MFShutdown só depois de todos os objetos do MF caírem.
    _mf: MfVivo,
}

// SEGURANÇA: todos os objetos do Media Foundation e do D3D11 aqui foram criados no MTA e
// objetos de MTA podem ser chamados de qualquer thread MTA. `Codificador` não é Sync e todos
// os métodos pedem `&mut self`, então nunca há duas chamadas ao mesmo tempo. A documentação
// pede para usar de uma thread de trabalho (MTA implícito via garantir_mta).
unsafe impl Send for Codificador {}

impl Codificador {
    /// Cria o encoder. Tenta os encoders de hardware da placa da `gpu`, na ordem que o
    /// Windows recomenda, e cai para o de software se nenhum aceitar a configuração.
    pub fn novo(gpu: &Gpu, config: ConfigCodificador) -> Resultado<Codificador> {
        garantir_mta();
        let mut config = config;
        config.largura &= !1;
        config.altura &= !1;
        config.fps = config.fps.max(1);
        if config.largura < 16 || config.altura < 16 {
            return Err(erro(format!(
                "tamanho de vídeo inválido: {}x{}",
                config.largura, config.altura
            )));
        }
        if !gpu.suporta_video() {
            return Err(erro(
                "a placa/driver não criou o dispositivo D3D11 com suporte a vídeo; sem ele não há conversão NV12 na GPU",
            ));
        }
        // MF iniciado durante a enumeração (cada Codificador mantém a própria referência).
        let _mf = MfVivo::iniciar()?;
        let mut falhas: Vec<String> = Vec::new();
        let mut candidatos = Vec::new();
        if !config.forcar_software {
            candidatos.extend(
                enumerar(true, Some(gpu.luid))
                    .into_iter()
                    .map(|(a, n)| (a, n, TipoEncoder::Hardware)),
            );
        }
        candidatos.extend(
            enumerar(false, None)
                .into_iter()
                .map(|(a, n)| (a, n, TipoEncoder::Software)),
        );
        for (ativador, nome, tipo) in candidatos {
            // O clone é só mais uma referência COM ao mesmo ativador, para poder desligá-lo
            // aqui se a montagem falhar.
            match Codificador::montar(gpu, &config, ativador.clone(), nome.clone(), tipo) {
                Ok(mut c) => {
                    c.recusas = falhas;
                    return Ok(c);
                }
                Err(e) => {
                    // SEGURANÇA: ShutdownObject libera o MFT que ActivateObject possa ter criado.
                    let _ = unsafe { ativador.ShutdownObject() };
                    falhas.push(format!("{nome} ({tipo:?}): {e}"));
                }
            }
        }
        Err(erro(format!(
            "nenhum encoder H.264 aceitou a configuração. Tentativas: [{}]",
            falhas.join("; ")
        )))
    }

    // NÃO TESTADO NO WINDOWS
    fn montar(
        gpu: &Gpu,
        config: &ConfigCodificador,
        ativador: IMFActivate,
        nome: String,
        tipo: TipoEncoder,
    ) -> Resultado<Codificador> {
        let mf = MfVivo::iniciar()?;
        let hardware = tipo == TipoEncoder::Hardware;
        // SEGURANÇA (este bloco): chamadas COM em objetos válidos, na ordem que a documentação
        // de MFTs assíncronos exige (destravar antes de qualquer outra coisa).
        unsafe {
            let mft: IMFTransform = ativador
                .ActivateObject()
                .ctx("IMFActivate::ActivateObject")?;
            let atributos = mft.GetAttributes().ok();

            // 1) MFT assíncrono (todo encoder de hardware é): destravar, senão qualquer
            //    chamada devolve MF_E_TRANSFORM_ASYNC_LOCKED.
            let mut assincrono = false;
            if let Some(a) = &atributos {
                if a.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
                    a.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)
                        .ctx("MF_TRANSFORM_ASYNC_UNLOCK")?;
                    assincrono = true;
                }
                let _ = a.SetUINT32(&MF_LOW_LATENCY, 1);
            }

            // 2) Entrega o nosso dispositivo D3D11 ao encoder (antes de definir os tipos).
            let mut gerente: Option<IMFDXGIDeviceManager> = None;
            if hardware {
                let consciente = atributos
                    .as_ref()
                    .map(|a| a.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) != 0)
                    .unwrap_or(false);
                if !consciente {
                    return Err(erro("encoder de hardware sem MF_SA_D3D11_AWARE"));
                }
                let mut ficha = 0u32;
                MFCreateDXGIDeviceManager(&mut ficha, &mut gerente)
                    .ctx("MFCreateDXGIDeviceManager")?;
                let g = gerente
                    .as_ref()
                    .ok_or_else(|| erro("MFCreateDXGIDeviceManager devolveu nulo"))?;
                g.ResetDevice(&gpu.dispositivo, ficha)
                    .ctx("IMFDXGIDeviceManager::ResetDevice")?;
                mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, g.as_raw() as usize)
                    .ctx("MFT_MESSAGE_SET_D3D_MANAGER")?;
            }

            // 3) Parâmetros de codificação. Alguns encoders só aceitam o modo de controle de
            //    taxa antes dos tipos; outros zeram o bitrate ao definir o tipo: por isso
            //    aplicamos antes e depois.
            let codec: Option<ICodecAPI> = mft.cast().ok();
            aplicar_codec(codec.as_ref(), config);

            // 4) Tipo de saída primeiro (encoders exigem), depois o de entrada.
            let perfil = match config.perfil {
                PerfilH264::BaseRestrito => eAVEncH264VProfile_ConstrainedBase.0,
                PerfilH264::Principal => eAVEncH264VProfile_Main.0,
                PerfilH264::Alto => eAVEncH264VProfile_High.0,
            } as u32;
            let saida = tipo_saida(config, perfil)?;
            if let Err(e) = mft.SetOutputType(0, &saida, 0) {
                // NÃO TESTADO NO WINDOWS: alguns drivers não conhecem o valor 256
                // (Constrained Baseline) e só aceitam 66 (Baseline). Sem quadros B e sem
                // FMO/ASO, o Baseline que eles geram é decodificável como Constrained.
                if config.perfil != PerfilH264::BaseRestrito {
                    return Err(Erro {
                        onde: "SetOutputType(H.264)".into(),
                        causa: Some(e),
                    });
                }
                let saida = tipo_saida(config, eAVEncH264VProfile_Base.0 as u32)?;
                mft.SetOutputType(0, &saida, 0)
                    .ctx("SetOutputType(H.264 Baseline)")?;
            }
            let entrada = tipo_entrada(&mft, config)?;
            mft.SetInputType(0, &entrada, 0).ctx("SetInputType(NV12)")?;
            aplicar_codec(codec.as_ref(), config);

            let info = mft.GetOutputStreamInfo(0).ctx("GetOutputStreamInfo")?;
            let fornece = info.dwFlags
                & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0)
                    as u32
                != 0;

            // 5) Alocador de texturas NV12 que o encoder aceita (hardware) ou texturas para
            //    copiar para a CPU (software).
            let mut alocador = None;
            let mut cpu = None;
            if let Some(g) = &gerente {
                let mut p = std::ptr::null_mut();
                MFCreateVideoSampleAllocatorEx(&IMFVideoSampleAllocatorEx::IID, &mut p)
                    .ctx("MFCreateVideoSampleAllocatorEx")?;
                let a = IMFVideoSampleAllocatorEx::from_raw(p);
                a.SetDirectXManager(g)
                    .ctx("IMFVideoSampleAllocator::SetDirectXManager")?;
                let mut attrs: Option<IMFAttributes> = None;
                MFCreateAttributes(&mut attrs, 2).ctx("MFCreateAttributes")?;
                let attrs = attrs.ok_or_else(|| erro("MFCreateAttributes devolveu nulo"))?;
                // RENDER_TARGET: o conversor de vídeo escreve nelas.
                attrs
                    .SetUINT32(&MF_SA_D3D11_BINDFLAGS, D3D11_BIND_RENDER_TARGET.0 as u32)
                    .ctx("MF_SA_D3D11_BINDFLAGS")?;
                attrs
                    .SetUINT32(&MF_SA_D3D11_USAGE, D3D11_USAGE_DEFAULT.0 as u32)
                    .ctx("MF_SA_D3D11_USAGE")?;
                // NÃO TESTADO NO WINDOWS: 2 iniciais, até 8 em uso ao mesmo tempo.
                a.InitializeSampleAllocatorEx(2, 8, &attrs, &entrada)
                    .ctx("InitializeSampleAllocatorEx")?;
                alocador = Some(a);
            } else {
                cpu = Some(SaidaCpu::nova(gpu, config.largura, config.altura)?);
            }

            let eventos: Option<IMFMediaEventGenerator> = if assincrono {
                Some(mft.cast().ctx("IMFTransform -> IMFMediaEventGenerator")?)
            } else {
                None
            };

            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .ctx("NOTIFY_BEGIN_STREAMING")?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .ctx("NOTIFY_START_OF_STREAM")?;

            let conversor = Conversor::novo(gpu, config.largura, config.altura)?;
            let cabecalho = ler_cabecalho(&mft);
            Ok(Codificador {
                config: config.clone(),
                tipo,
                nome,
                mft,
                eventos,
                codec,
                alocador,
                _gerente: gerente,
                ativador: Some(ativador),
                conversor,
                cpu,
                fornece_amostras: fornece,
                tam_saida: info.cbSize,
                pedidos_entrada: 0,
                cabecalho,
                pedir_chave: false,
                ultima_tinha_chave: false,
                primeiro_tempo: None,
                ultimo_tempo: -1,
                gpu: gpu.clone(),
                recusas: Vec::new(),
                _mf: mf,
            })
        }
    }

    /// Nome do MFT em uso (ex.: "NVIDIA H.264 Encoder MFT").
    pub fn nome_encoder(&self) -> &str {
        &self.nome
    }

    /// Encoders que foram tentados antes deste e recusaram, com o motivo (útil para
    /// entender por que caiu no software).
    pub fn recusas(&self) -> &[String] {
        &self.recusas
    }

    /// Hardware ou software.
    pub fn tipo(&self) -> TipoEncoder {
        self.tipo
    }

    /// Configuração em uso (com tamanho já arredondado).
    pub fn config(&self) -> &ConfigCodificador {
        &self.config
    }

    /// SPS+PPS mais recentes em Annex-B (vazio até o encoder informar).
    pub fn cabecalho(&self) -> &[u8] {
        &self.cabecalho
    }

    /// A última saída de [`codificar`](Self::codificar) tinha um quadro-chave (IDR).
    pub fn ultima_tinha_chave(&self) -> bool {
        self.ultima_tinha_chave
    }

    /// O próximo quadro sai como quadro-chave (IDR). Use quando alguém entra na sala ou o
    /// receptor pede (PLI/FIR).
    pub fn pedir_quadro_chave(&mut self) {
        self.pedir_chave = true;
    }

    /// Muda o bitrate alvo em pleno fluxo (CBR).
    pub fn mudar_bitrate(&mut self, bitrate: u32) -> Resultado<()> {
        self.config.bitrate = bitrate;
        let codec = self
            .codec
            .as_ref()
            .ok_or_else(|| erro("encoder sem ICodecAPI: não dá para mudar o bitrate"))?;
        // SEGURANÇA: VARIANT local válido durante a chamada.
        unsafe { codec.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(bitrate)) }
            .ctx("CODECAPI_AVEncCommonMeanBitRate")
    }

    /// Codifica um quadro capturado. Devolve os bytes H.264 Annex-B que o encoder já soltou
    /// (normalmente o próprio quadro; pode vir vazio se o encoder segurar um quadro, e o
    /// conteúdo sai na chamada seguinte).
    pub fn codificar(&mut self, quadro: &Quadro) -> Resultado<Vec<u8>> {
        self.codificar_textura(
            quadro.textura(),
            quadro.largura(),
            quadro.altura(),
            quadro.tempo_100ns(),
        )
    }

    /// Como [`codificar`](Self::codificar), mas com uma textura BGRA qualquer do mesmo
    /// dispositivo (ex.: câmera ou composição feita pelo app). `largura`×`altura` é a área
    /// útil no canto superior esquerdo; `tempo_100ns` no relógio do QPC.
    // NÃO TESTADO NO WINDOWS
    pub fn codificar_textura(
        &mut self,
        textura: &ID3D11Texture2D,
        largura: u32,
        altura: u32,
        tempo_100ns: i64,
    ) -> Resultado<Vec<u8>> {
        let mut saida = Vec::new();
        let base = *self.primeiro_tempo.get_or_insert(tempo_100ns);
        let mut tempo = tempo_100ns - base;
        if tempo <= self.ultimo_tempo {
            tempo = self.ultimo_tempo + 1;
        }
        self.ultimo_tempo = tempo;
        let duracao = 10_000_000 / self.config.fps as i64;

        let amostra = if self.alocador.is_some() {
            self.amostra_gpu(textura, largura, altura, &mut saida)?
        } else {
            self.amostra_cpu(textura, largura, altura)?
        };
        // SEGURANÇA: amostra válida, valores simples.
        unsafe {
            amostra.SetSampleTime(tempo).ctx("SetSampleTime")?;
            amostra
                .SetSampleDuration(duracao)
                .ctx("SetSampleDuration")?;
        }

        if self.eventos.is_some() {
            self.codificar_assincrono(&amostra, &mut saida)?;
        } else {
            self.codificar_sincrono(&amostra, &mut saida)?;
        }
        self.ultima_tinha_chave = annexb::tem_idr(&saida);
        Ok(saida)
    }

    fn intervalo_quadro(&self) -> Duration {
        Duration::from_micros(1_000_000 / self.config.fps as u64)
    }

    fn aplicar_pedido_chave(&mut self) {
        if !std::mem::take(&mut self.pedir_chave) {
            return;
        }
        if let Some(codec) = &self.codec {
            // SEGURANÇA: VARIANT local válido durante a chamada.
            let _ =
                unsafe { codec.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1u32)) };
        }
    }

    /// Pega uma textura NV12 do alocador do MF e converte o quadro para ela na GPU.
    // NÃO TESTADO NO WINDOWS
    fn amostra_gpu(
        &mut self,
        textura: &ID3D11Texture2D,
        largura: u32,
        altura: u32,
        saida: &mut Vec<u8>,
    ) -> Resultado<IMFSample> {
        let limite = Instant::now() + self.intervalo_quadro() * 4 + Duration::from_millis(20);
        let amostra = loop {
            let alocador = self.alocador.as_ref().ok_or_else(|| erro("sem alocador"))?;
            // SEGURANÇA: alocador inicializado em montar().
            match unsafe { alocador.AllocateSample() } {
                Ok(s) => break s,
                // Todas as texturas estão com o encoder: deixa ele andar (soltar saídas).
                Err(e) if e.code() == MF_E_SAMPLEALLOCATOR_EMPTY && self.eventos.is_some() => {
                    if let Evento::Nenhum = self.esperar_evento(saida, limite)? {
                        return Err(erro("o encoder não devolveu nenhuma textura NV12 a tempo"));
                    }
                }
                Err(e) => {
                    return Err(Erro {
                        onde: "IMFVideoSampleAllocator::AllocateSample".into(),
                        causa: Some(e),
                    })
                }
            }
        };
        // SEGURANÇA: a amostra do alocador DXGI tem exatamente um buffer IMFDXGIBuffer, cuja
        // textura pertence ao nosso dispositivo (o mesmo do IMFDXGIDeviceManager).
        let (destino, sub) = unsafe {
            let buffer = amostra.GetBufferByIndex(0).ctx("GetBufferByIndex(0)")?;
            let dxgi: IMFDXGIBuffer = buffer.cast().ctx("IMFMediaBuffer -> IMFDXGIBuffer")?;
            let mut p = std::ptr::null_mut();
            dxgi.GetResource(&ID3D11Texture2D::IID, &mut p)
                .ctx("IMFDXGIBuffer::GetResource")?;
            let destino = ID3D11Texture2D::from_raw(p);
            let sub = dxgi.GetSubresourceIndex().ctx("GetSubresourceIndex")?;
            // Tamanho "útil" do buffer = tamanho do NV12, para encoders que conferem.
            let _ = buffer.SetCurrentLength(self.config.largura * self.config.altura * 3 / 2);
            (destino, sub)
        };
        self.conversor
            .converter(textura, largura, altura, &destino, sub)?;
        Ok(amostra)
    }

    /// Caminho de software: converte na GPU, copia o NV12 para a CPU e monta a amostra.
    // NÃO TESTADO NO WINDOWS
    fn amostra_cpu(
        &mut self,
        textura: &ID3D11Texture2D,
        largura: u32,
        altura: u32,
    ) -> Resultado<IMFSample> {
        let (w, h) = (self.config.largura, self.config.altura);
        let cpu = self
            .cpu
            .as_ref()
            .ok_or_else(|| erro("sem texturas do caminho de software"))?;
        let (nv12, staging) = (cpu.nv12.clone(), cpu.staging.clone());
        self.conversor
            .converter(textura, largura, altura, &nv12, 0)?;
        let tamanho = w * h * 3 / 2;
        // SEGURANÇA (este bloco): Map/Unmap pareados na mesma textura staging; o ponteiro
        // mapeado só é lido dentro dos limites RowPitch × (altura + altura/2), que é o layout
        // NV12 do D3D11 (plano Y seguido do plano UV intercalado); o buffer do MF é travado
        // e destravado em seguida e recebe exatamente `tamanho` bytes.
        unsafe {
            let ctx = &self.gpu.contexto;
            ctx.CopyResource(&staging, &nv12);
            let mut mapa = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapa))
                .ctx("Map(staging NV12)")?;
            let buffer = MFCreateMemoryBuffer(tamanho);
            let buffer = match buffer {
                Ok(b) => b,
                Err(e) => {
                    ctx.Unmap(&staging, 0);
                    return Err(Erro {
                        onde: "MFCreateMemoryBuffer".into(),
                        causa: Some(e),
                    });
                }
            };
            let mut destino: *mut u8 = std::ptr::null_mut();
            if let Err(e) = buffer.Lock(&mut destino, None, None) {
                ctx.Unmap(&staging, 0);
                return Err(Erro {
                    onde: "IMFMediaBuffer::Lock".into(),
                    causa: Some(e),
                });
            }
            let origem = mapa.pData as *const u8;
            let passo = mapa.RowPitch as usize;
            for linha in 0..(h + h / 2) as usize {
                std::ptr::copy_nonoverlapping(
                    origem.add(linha * passo),
                    destino.add(linha * w as usize),
                    w as usize,
                );
            }
            let _ = buffer.Unlock();
            ctx.Unmap(&staging, 0);
            buffer.SetCurrentLength(tamanho).ctx("SetCurrentLength")?;
            let amostra = MFCreateSample().ctx("MFCreateSample")?;
            amostra.AddBuffer(&buffer).ctx("AddBuffer")?;
            Ok(amostra)
        }
    }

    /// MFT assíncrono (hardware): só se chama ProcessInput depois de METransformNeedInput e
    /// ProcessOutput depois de METransformHaveOutput.
    // NÃO TESTADO NO WINDOWS
    fn codificar_assincrono(&mut self, amostra: &IMFSample, saida: &mut Vec<u8>) -> Resultado<()> {
        let limite = Instant::now() + Duration::from_secs(1);
        while self.pedidos_entrada == 0 {
            if let Evento::Nenhum = self.esperar_evento(saida, limite)? {
                return Err(erro("o encoder não pediu entrada em 1 s (travou?)"));
            }
        }
        self.aplicar_pedido_chave();
        // SEGURANÇA: amostra válida; o encoder guarda a própria referência.
        unsafe { self.mft.ProcessInput(0, amostra, 0) }.ctx("ProcessInput")?;
        self.pedidos_entrada -= 1;

        // Espera a saída deste quadro, mas sem segurar a thread mais que ~3 quadros: se o
        // encoder estiver com fila, o resto sai na próxima chamada.
        let limite = Instant::now() + (self.intervalo_quadro() * 3).max(Duration::from_millis(30));
        let mut saiu = false;
        loop {
            match self.esperar_evento(saida, limite)? {
                Evento::DeuSaida => saiu = true,
                Evento::PediuEntrada | Evento::Outro => {}
                Evento::Nenhum => break,
            }
            if saiu && self.pedidos_entrada > 0 {
                break;
            }
        }
        Ok(())
    }

    /// Lê o próximo evento do MFT assíncrono (sem bloquear, repetindo até `limite`) e trata.
    fn esperar_evento(&mut self, saida: &mut Vec<u8>, limite: Instant) -> Resultado<Evento> {
        let eventos = self
            .eventos
            .clone()
            .ok_or_else(|| erro("MFT sem eventos"))?;
        let evento = loop {
            // SEGURANÇA: chamada simples; NO_WAIT nunca bloqueia.
            match unsafe { eventos.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(e) => break e,
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => {
                    if Instant::now() >= limite {
                        return Ok(Evento::Nenhum);
                    }
                    // O sleep do Rust no Windows 10 1803+ usa timer de alta resolução.
                    std::thread::sleep(Duration::from_micros(200));
                }
                Err(e) => {
                    return Err(Erro {
                        onde: "IMFMediaEventGenerator::GetEvent".into(),
                        causa: Some(e),
                    })
                }
            }
        };
        // SEGURANÇA: leitura de campos de um evento válido.
        let (tipo, status) = unsafe {
            (
                evento.GetType().ctx("IMFMediaEvent::GetType")?,
                evento.GetStatus().ctx("GetStatus")?,
            )
        };
        status.ok().ctx("evento de erro do encoder")?;
        if tipo == METransformNeedInput.0 as u32 {
            self.pedidos_entrada += 1;
            Ok(Evento::PediuEntrada)
        } else if tipo == METransformHaveOutput.0 as u32 {
            match self.puxar_saida(saida)? {
                Puxou::Saiu => Ok(Evento::DeuSaida),
                _ => Ok(Evento::Outro),
            }
        } else {
            Ok(Evento::Outro)
        }
    }

    /// MFT síncrono (software): ProcessInput e depois ProcessOutput até pedir mais entrada.
    // NÃO TESTADO NO WINDOWS
    fn codificar_sincrono(&mut self, amostra: &IMFSample, saida: &mut Vec<u8>) -> Resultado<()> {
        self.aplicar_pedido_chave();
        // SEGURANÇA: amostra válida.
        match unsafe { self.mft.ProcessInput(0, amostra, 0) } {
            Ok(()) => {}
            Err(e) if e.code() == MF_E_NOTACCEPTING => {
                // Ainda tem saída pendente: esvazia e tenta de novo.
                while let Puxou::Saiu | Puxou::MudouFormato = self.puxar_saida(saida)? {}
                // SEGURANÇA: idem.
                unsafe { self.mft.ProcessInput(0, amostra, 0) }
                    .ctx("ProcessInput (2ª tentativa)")?;
            }
            Err(e) => {
                return Err(Erro {
                    onde: "ProcessInput".into(),
                    causa: Some(e),
                })
            }
        }
        while let Puxou::Saiu | Puxou::MudouFormato = self.puxar_saida(saida)? {}
        Ok(())
    }

    /// Uma chamada de ProcessOutput.
    fn puxar_saida(&mut self, saida: &mut Vec<u8>) -> Resultado<Puxou> {
        let nossa = if self.fornece_amostras {
            None
        } else {
            let tamanho = if self.tam_saida > 0 {
                self.tam_saida
            } else {
                self.config.largura * self.config.altura * 3 / 2
            };
            // SEGURANÇA: criação simples de amostra + buffer de memória.
            Some(unsafe {
                let b = MFCreateMemoryBuffer(tamanho).ctx("MFCreateMemoryBuffer(saída)")?;
                let s = MFCreateSample().ctx("MFCreateSample(saída)")?;
                s.AddBuffer(&b).ctx("AddBuffer(saída)")?;
                s
            })
        };
        let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: ManuallyDrop::new(nossa),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        }];
        let mut status = 0u32;
        // SEGURANÇA: array de 1 buffer de saída para o fluxo 0. Depois da chamada retomamos a
        // posse de pSample e pEvents com ManuallyDrop::take (o MFT pode ter posto uma amostra
        // própria e uma coleção de eventos, já com referência para nós), soltando-os uma vez.
        let r = unsafe { self.mft.ProcessOutput(0, &mut buffers, &mut status) };
        let amostra = unsafe { ManuallyDrop::take(&mut buffers[0].pSample) };
        let _eventos = unsafe { ManuallyDrop::take(&mut buffers[0].pEvents) };
        match r {
            Ok(()) => {}
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                return Ok(Puxou::PrecisaEntrada)
            }
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                self.renegociar_saida()?;
                return Ok(Puxou::MudouFormato);
            }
            Err(e) => {
                return Err(Erro {
                    onde: "ProcessOutput".into(),
                    causa: Some(e),
                })
            }
        }
        let Some(amostra) = amostra else {
            return Ok(Puxou::MudouFormato);
        };
        self.anexar(&amostra, saida)?;
        Ok(Puxou::Saiu)
    }

    /// O encoder mudou o formato de saída (acontece com alguns drivers no começo).
    fn renegociar_saida(&mut self) -> Resultado<()> {
        // SEGURANÇA: chamadas COM simples no MFT válido.
        unsafe {
            let t = self
                .mft
                .GetOutputAvailableType(0, 0)
                .ctx("GetOutputAvailableType")?;
            self.mft
                .SetOutputType(0, &t, 0)
                .ctx("SetOutputType (renegociação)")?;
            if let Ok(info) = self.mft.GetOutputStreamInfo(0) {
                self.fornece_amostras = info.dwFlags
                    & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0
                        | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32
                    != 0;
                self.tam_saida = info.cbSize;
            }
        }
        let c = ler_cabecalho(&self.mft);
        if !c.is_empty() {
            self.cabecalho = c;
        }
        Ok(())
    }

    /// Copia os bytes de uma amostra de saída, garantindo SPS/PPS antes de todo IDR.
    fn anexar(&mut self, amostra: &IMFSample, saida: &mut Vec<u8>) -> Resultado<()> {
        // SEGURANÇA: Lock/Unlock pareados; lemos exatamente `tamanho` bytes do buffer travado.
        let (dados, ponto_limpo) = unsafe {
            let buffer = amostra
                .ConvertToContiguousBuffer()
                .ctx("ConvertToContiguousBuffer")?;
            let mut p: *mut u8 = std::ptr::null_mut();
            let mut tamanho = 0u32;
            buffer
                .Lock(&mut p, None, Some(&mut tamanho))
                .ctx("IMFMediaBuffer::Lock (saída)")?;
            let dados = if p.is_null() {
                Vec::new()
            } else {
                std::slice::from_raw_parts(p, tamanho as usize).to_vec()
            };
            let _ = buffer.Unlock();
            (
                dados,
                amostra
                    .GetUINT32(&MFSampleExtension_CleanPoint)
                    .unwrap_or(0)
                    != 0,
            )
        };
        if annexb::tem_sps(&dados) {
            let c = annexb::extrair_sps_pps(&dados);
            if !c.is_empty() {
                self.cabecalho = c;
            }
        } else if (ponto_limpo || annexb::tem_idr(&dados)) && !self.cabecalho.is_empty() {
            saida.extend_from_slice(&self.cabecalho);
        }
        saida.extend_from_slice(&dados);
        Ok(())
    }
}

impl Drop for Codificador {
    fn drop(&mut self) {
        // SEGURANÇA: mensagens de fim de fluxo e desligamento, cada uma uma vez, antes de os
        // campos caírem; erros são ignorados (estamos desmontando).
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if let Some(a) = &self.alocador {
                let _ = a.UninitializeSampleAllocator();
            }
            // MFTs assíncronos implementam IMFShutdown e pedem Shutdown no fim (libera as
            // threads internas do driver).
            if self.eventos.is_some() {
                if let Ok(s) = self.mft.cast::<IMFShutdown>() {
                    let _ = s.Shutdown();
                }
            }
            if let Some(a) = &self.ativador {
                // A documentação do IMFActivate pede ShutdownObject quando o MFT não é mais usado.
                let _ = a.ShutdownObject();
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Ajuda: enumeração, tipos, ICodecAPI
// ---------------------------------------------------------------------------------------------

/// Lista encoders H.264 (NV12 → H.264). Hardware: os da placa `luid` primeiro.
// NÃO TESTADO NO WINDOWS
fn enumerar(hardware: bool, luid: Option<LUID>) -> Vec<(IMFActivate, String)> {
    let entrada = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_NV12,
    };
    let saida = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };
    let flags = if hardware {
        MFT_ENUM_FLAG(MFT_ENUM_FLAG_HARDWARE.0 | MFT_ENUM_FLAG_SORTANDFILTER.0)
    } else {
        MFT_ENUM_FLAG(MFT_ENUM_FLAG_SYNCMFT.0 | MFT_ENUM_FLAG_SORTANDFILTER.0)
    };
    let mut lista: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut n = 0u32;

    // MFTEnum2 (Windows 10 1703+) com MFT_ENUM_ADAPTER_LUID filtra pela placa certa.
    if let Some(luid) = luid {
        // SEGURANÇA: atributos locais; o LUID é copiado como blob de 8 bytes (LowPart,
        // HighPart), que é o layout que a documentação de MFTEnum2 usa.
        unsafe {
            let mut attrs: Option<IMFAttributes> = None;
            if MFCreateAttributes(&mut attrs, 1).is_ok() {
                if let Some(a) = attrs {
                    let mut bytes = [0u8; 8];
                    bytes[..4].copy_from_slice(&luid.LowPart.to_le_bytes());
                    bytes[4..].copy_from_slice(&luid.HighPart.to_le_bytes());
                    if a.SetBlob(&MFT_ENUM_ADAPTER_LUID, &bytes).is_ok()
                        && MFTEnum2(
                            MFT_CATEGORY_VIDEO_ENCODER,
                            flags,
                            Some(&entrada),
                            Some(&saida),
                            &a,
                            &mut lista,
                            &mut n,
                        )
                        .is_err()
                    {
                        lista = std::ptr::null_mut();
                        n = 0;
                    }
                }
            }
        }
    }
    if lista.is_null() || n == 0 {
        // SEGURANÇA: ponteiros de saída locais.
        if unsafe {
            MFTEnumEx(
                MFT_CATEGORY_VIDEO_ENCODER,
                flags,
                Some(&entrada),
                Some(&saida),
                &mut lista,
                &mut n,
            )
        }
        .is_err()
        {
            return Vec::new();
        }
    }
    if lista.is_null() {
        return Vec::new();
    }
    let mut saida_vec = Vec::with_capacity(n as usize);
    // SEGURANÇA: o MF devolve um array de `n` ponteiros IMFActivate alocado com
    // CoTaskMemAlloc. `take` move cada referência para nós (o Release acontece no Drop do
    // nosso valor) e depois liberamos só o array.
    unsafe {
        let itens = std::slice::from_raw_parts_mut(lista, n as usize);
        for item in itens.iter_mut() {
            if let Some(a) = item.take() {
                let nome = nome_mft(&a);
                saida_vec.push((a, nome));
            }
        }
        CoTaskMemFree(Some(lista as *const _));
    }
    saida_vec
}

fn nome_mft(a: &IMFActivate) -> String {
    let mut p = windows_core::PWSTR::null();
    let mut tam = 0u32;
    // SEGURANÇA: GetAllocatedString aloca com CoTaskMemAlloc; pwstr_para_string libera.
    unsafe {
        if a.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut p, &mut tam)
            .is_ok()
        {
            return pwstr_para_string(p);
        }
    }
    "(sem nome)".into()
}

fn empacotar(alto: u32, baixo: u32) -> u64 {
    ((alto as u64) << 32) | baixo as u64
}

/// Marca BT.709 de faixa limitada (o que o conversor produz e o que os navegadores esperam).
fn marcar_cor(t: &IMFMediaType) {
    // SEGURANÇA: só atributos simples num tipo válido; erros ignorados (são opcionais).
    unsafe {
        let _ = t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32);
        let _ = t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
        let _ = t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32);
        let _ = t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32);
    }
}

fn tipo_saida(c: &ConfigCodificador, perfil: u32) -> Resultado<IMFMediaType> {
    // SEGURANÇA: criação e preenchimento de um tipo de mídia novo.
    unsafe {
        let t = MFCreateMediaType().ctx("MFCreateMediaType")?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .ctx("MF_MT_MAJOR_TYPE")?;
        t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)
            .ctx("MF_MT_SUBTYPE")?;
        t.SetUINT32(&MF_MT_AVG_BITRATE, c.bitrate)
            .ctx("MF_MT_AVG_BITRATE")?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, empacotar(c.largura, c.altura))
            .ctx("MF_MT_FRAME_SIZE")?;
        t.SetUINT64(&MF_MT_FRAME_RATE, empacotar(c.fps, 1))
            .ctx("MF_MT_FRAME_RATE")?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, empacotar(1, 1))
            .ctx("MF_MT_PIXEL_ASPECT_RATIO")?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            .ctx("MF_MT_INTERLACE_MODE")?;
        t.SetUINT32(&MF_MT_MPEG2_PROFILE, perfil)
            .ctx("MF_MT_MPEG2_PROFILE")?;
        marcar_cor(&t);
        Ok(t)
    }
}

/// Escolhe o tipo NV12 que o encoder oferece (preserva atributos que o driver quer) e
/// completa com tamanho e taxa; se ele não oferecer, monta um do zero.
fn tipo_entrada(mft: &IMFTransform, c: &ConfigCodificador) -> Resultado<IMFMediaType> {
    // SEGURANÇA: enumeração e preenchimento de tipos de mídia em objetos válidos.
    unsafe {
        let mut escolhido = None;
        for i in 0..64 {
            let Ok(t) = mft.GetInputAvailableType(0, i) else {
                break;
            };
            if t.GetGUID(&MF_MT_SUBTYPE).ok() == Some(MFVideoFormat_NV12) {
                escolhido = Some(t);
                break;
            }
        }
        let t = match escolhido {
            Some(t) => t,
            None => {
                let t = MFCreateMediaType().ctx("MFCreateMediaType")?;
                t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                    .ctx("MF_MT_MAJOR_TYPE")?;
                t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
                    .ctx("MF_MT_SUBTYPE")?;
                t
            }
        };
        t.SetUINT64(&MF_MT_FRAME_SIZE, empacotar(c.largura, c.altura))
            .ctx("MF_MT_FRAME_SIZE (entrada)")?;
        t.SetUINT64(&MF_MT_FRAME_RATE, empacotar(c.fps, 1))
            .ctx("MF_MT_FRAME_RATE (entrada)")?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, empacotar(1, 1))
            .ctx("MF_MT_PIXEL_ASPECT_RATIO (entrada)")?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            .ctx("MF_MT_INTERLACE_MODE (entrada)")?;
        marcar_cor(&t);
        Ok(t)
    }
}

fn definir(codec: &ICodecAPI, api: &GUID, valor: VARIANT) -> bool {
    // SEGURANÇA: VARIANT local válido durante a chamada; o VARIANT é liberado no Drop.
    unsafe { codec.SetValue(api, &valor) }.is_ok()
}

/// Baixa latência, CBR, sem quadros B e GOP. Cada encoder suporta um subconjunto; o que não
/// for suportado é ignorado (o encoder segue com o padrão dele).
fn aplicar_codec(codec: Option<&ICodecAPI>, c: &ConfigCodificador) {
    let Some(codec) = codec else { return };
    definir(
        codec,
        &CODECAPI_AVEncCommonRateControlMode,
        VARIANT::from(eAVEncCommonRateControlMode_CBR.0 as u32),
    );
    definir(
        codec,
        &CODECAPI_AVEncCommonMeanBitRate,
        VARIANT::from(c.bitrate),
    );
    definir(codec, &CODECAPI_AVLowLatencyMode, VARIANT::from(true));
    definir(
        codec,
        &CODECAPI_AVEncMPVDefaultBPictureCount,
        VARIANT::from(0u32),
    );
    if c.intervalo_chave > 0 {
        definir(
            codec,
            &CODECAPI_AVEncMPVGOPSize,
            VARIANT::from(c.intervalo_chave),
        );
    }
}

/// Lê o SPS/PPS do tipo de saída atual (MF_MT_MPEG_SEQUENCE_HEADER), se o encoder informar.
fn ler_cabecalho(mft: &IMFTransform) -> Vec<u8> {
    // SEGURANÇA: leitura de blob para um Vec do tamanho informado pelo próprio atributo.
    unsafe {
        let Ok(t) = mft.GetOutputCurrentType(0) else {
            return Vec::new();
        };
        let Ok(tam) = t.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) else {
            return Vec::new();
        };
        let mut v = vec![0u8; tam as usize];
        if t.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut v, None)
            .is_err()
        {
            return Vec::new();
        }
        annexb::normalizar_cabecalho(&v)
    }
}

impl SaidaCpu {
    fn nova(gpu: &Gpu, w: u32, h: u32) -> Resultado<Self> {
        let mut desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut nv12 = None;
        let mut staging = None;
        // SEGURANÇA: descrições válidas e ponteiros de saída locais.
        unsafe {
            gpu.dispositivo
                .CreateTexture2D(&desc, None, Some(&mut nv12))
                .ctx("CreateTexture2D(NV12)")?;
            desc.Usage = D3D11_USAGE_STAGING;
            desc.BindFlags = 0;
            desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            gpu.dispositivo
                .CreateTexture2D(&desc, None, Some(&mut staging))
                .ctx("CreateTexture2D(NV12 staging)")?;
        }
        Ok(SaidaCpu {
            nv12: nv12.ok_or_else(|| erro("textura NV12 nula"))?,
            staging: staging.ok_or_else(|| erro("textura staging nula"))?,
        })
    }
}

// ---------------------------------------------------------------------------------------------
// Conversor BGRA → NV12 na GPU (ID3D11VideoProcessor)
// ---------------------------------------------------------------------------------------------

struct Processador {
    entrada: (u32, u32),
    enumerador: ID3D11VideoProcessorEnumerator,
    processador: ID3D11VideoProcessor,
}

/// Usa o processador de vídeo fixo da GPU (o mesmo que os players usam), que converte cor,
/// escala e coloca faixas pretas num passo só, sem shader nosso.
struct Conversor {
    dispositivo_video: ID3D11VideoDevice,
    contexto_video: ID3D11VideoContext,
    saida: (u32, u32),
    atual: Option<Processador>,
}

impl Conversor {
    fn novo(gpu: &Gpu, largura: u32, altura: u32) -> Resultado<Self> {
        Ok(Conversor {
            dispositivo_video: gpu
                .dispositivo
                .cast()
                .ctx("ID3D11Device -> ID3D11VideoDevice")?,
            contexto_video: gpu
                .contexto
                .cast()
                .ctx("ID3D11DeviceContext -> ID3D11VideoContext")?,
            saida: (largura, altura),
            atual: None,
        })
    }

    /// Cria (ou recria, se o tamanho da textura de entrada mudou) o processador de vídeo.
    // NÃO TESTADO NO WINDOWS
    fn garantir(&mut self, entrada: (u32, u32)) -> Resultado<()> {
        if self.atual.as_ref().map(|p| p.entrada) == Some(entrada) {
            return Ok(());
        }
        let taxa = DXGI_RATIONAL {
            Numerator: 60,
            Denominator: 1,
        };
        let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: taxa,
            InputWidth: entrada.0,
            InputHeight: entrada.1,
            OutputFrameRate: taxa,
            OutputWidth: self.saida.0,
            OutputHeight: self.saida.1,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        };
        // SEGURANÇA: descrição local válida; os objetos devolvidos têm referência própria.
        let (enumerador, processador) = unsafe {
            let e = self
                .dispositivo_video
                .CreateVideoProcessorEnumerator(&desc)
                .ctx("CreateVideoProcessorEnumerator")?;
            let p = self
                .dispositivo_video
                .CreateVideoProcessor(&e, 0)
                .ctx("CreateVideoProcessor")?;
            (e, p)
        };
        // SEGURANÇA: configuração de estado do processador recém-criado.
        unsafe {
            let ctx = &self.contexto_video;
            ctx.VideoProcessorSetStreamFrameFormat(
                &processador,
                0,
                D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            );
            // Sem "melhorias" automáticas do driver (nitidez, redução de ruído): custam tempo.
            ctx.VideoProcessorSetStreamAutoProcessingMode(&processador, 0, false);
            // Fundo preto em YCbCr de faixa limitada (Y=16, Cb=Cr=128).
            let preto = D3D11_VIDEO_COLOR {
                Anonymous: D3D11_VIDEO_COLOR_0 {
                    YCbCr: D3D11_VIDEO_COLOR_YCbCrA {
                        Y: 16.0 / 255.0,
                        Cb: 0.5,
                        Cr: 0.5,
                        A: 1.0,
                    },
                },
            };
            ctx.VideoProcessorSetOutputBackgroundColor(&processador, true, &preto);
            // Entrada: RGB de faixa completa (tela do Windows). Saída: BT.709 faixa limitada.
            if let Ok(ctx1) = ctx.cast::<ID3D11VideoContext1>() {
                ctx1.VideoProcessorSetStreamColorSpace1(
                    &processador,
                    0,
                    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
                );
                ctx1.VideoProcessorSetOutputColorSpace1(
                    &processador,
                    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
                );
            }
        }
        self.atual = Some(Processador {
            entrada,
            enumerador,
            processador,
        });
        Ok(())
    }

    /// Converte a área útil `largura`×`altura` de `origem` (BGRA) para `destino` (NV12,
    /// sub-recurso `sub`), escalando com proporção e faixas pretas.
    // NÃO TESTADO NO WINDOWS
    fn converter(
        &mut self,
        origem: &ID3D11Texture2D,
        largura: u32,
        altura: u32,
        destino: &ID3D11Texture2D,
        sub: u32,
    ) -> Resultado<()> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SEGURANÇA: só lê a descrição.
        unsafe { origem.GetDesc(&mut desc) };
        self.garantir((desc.Width, desc.Height))?;
        let p = self
            .atual
            .as_ref()
            .ok_or_else(|| erro("processador de vídeo ausente"))?;

        let desc_entrada = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPIV {
                    MipSlice: 0,
                    ArraySlice: 0,
                },
            },
        };
        // As texturas do alocador do MF podem ser fatias de um array de texturas.
        let desc_saida = if sub == 0 {
            D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                },
            }
        } else {
            D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2DARRAY,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                    Texture2DArray: D3D11_TEX2D_ARRAY_VPOV {
                        MipSlice: 0,
                        FirstArraySlice: sub,
                        ArraySize: 1,
                    },
                },
            }
        };
        let mut vista_entrada: Option<ID3D11VideoProcessorInputView> = None;
        let mut vista_saida: Option<ID3D11VideoProcessorOutputView> = None;
        // SEGURANÇA: descrições locais; texturas e enumerador válidos do mesmo dispositivo.
        unsafe {
            self.dispositivo_video
                .CreateVideoProcessorInputView(
                    origem,
                    &p.enumerador,
                    &desc_entrada,
                    Some(&mut vista_entrada),
                )
                .ctx("CreateVideoProcessorInputView (BGRA)")?;
            self.dispositivo_video
                .CreateVideoProcessorOutputView(
                    destino,
                    &p.enumerador,
                    &desc_saida,
                    Some(&mut vista_saida),
                )
                .ctx("CreateVideoProcessorOutputView (NV12)")?;
        }
        let vista_saida = vista_saida.ok_or_else(|| erro("vista de saída nula"))?;

        let (sw, sh) = self.saida;
        let origem_ret = RECT {
            left: 0,
            top: 0,
            right: largura as i32,
            bottom: altura as i32,
        };
        let destino_ret = caber(largura, altura, sw, sh);
        let alvo = RECT {
            left: 0,
            top: 0,
            right: sw as i32,
            bottom: sh as i32,
        };

        let mut fluxo = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: ManuallyDrop::new(vista_entrada),
            ..Default::default()
        };
        // SEGURANÇA: retângulos locais; `fluxo` aponta para a vista de entrada viva. Depois do
        // Blt soltamos manualmente a referência guardada no ManuallyDrop (senão vazaria).
        let r = unsafe {
            let ctx = &self.contexto_video;
            ctx.VideoProcessorSetStreamSourceRect(&p.processador, 0, true, Some(&origem_ret));
            ctx.VideoProcessorSetStreamDestRect(&p.processador, 0, true, Some(&destino_ret));
            ctx.VideoProcessorSetOutputTargetRect(&p.processador, true, Some(&alvo));
            let r = ctx.VideoProcessorBlt(
                &p.processador,
                &vista_saida,
                0,
                std::slice::from_ref(&fluxo),
            );
            ManuallyDrop::drop(&mut fluxo.pInputSurface);
            r
        };
        r.ctx("VideoProcessorBlt (BGRA → NV12)")
    }
}

/// Retângulo centralizado que cabe `w`×`h` dentro de `sw`×`sh` mantendo a proporção
/// (coordenadas pares, por causa do NV12).
fn caber(w: u32, h: u32, sw: u32, sh: u32) -> RECT {
    if w == 0 || h == 0 {
        return RECT {
            left: 0,
            top: 0,
            right: sw as i32,
            bottom: sh as i32,
        };
    }
    let (w, h, sw, sh) = (w as u64, h as u64, sw as u64, sh as u64);
    let (dw, dh) = if w * sh > h * sw {
        (sw, h * sw / w)
    } else {
        (w * sh / h, sh)
    };
    let (dw, dh) = (dw & !1, dh & !1);
    let x = ((sw - dw) / 2) & !1;
    let y = ((sh - dh) / 2) & !1;
    RECT {
        left: x as i32,
        top: y as i32,
        right: (x + dw) as i32,
        bottom: (y + dh) as i32,
    }
}
