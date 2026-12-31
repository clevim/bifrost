//! Captura de áudio com WASAPI.
//!
//! Três jeitos:
//! - **Loopback do sistema** ([`ModoAudio::Sistema`]): o que sai na saída padrão, tudo
//!   misturado. É o loopback clássico (`AUDCLNT_STREAMFLAGS_LOOPBACK` no endpoint de saída).
//! - **Loopback por processo** ([`ModoAudio::ApenasProcesso`] e [`ModoAudio::TudoMenosProcesso`]):
//!   Windows 10 2004 (build 19041)+. `ActivateAudioInterfaceAsync` no dispositivo virtual
//!   `VAD\Process_Loopback` com `AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK`. Captura só a
//!   árvore de um processo (o jogo e os filhos dele) ou tudo MENOS a árvore de um processo
//!   (ex.: tudo menos o próprio Bifrost, para não ter eco da chamada). Baseado no exemplo
//!   oficial "ApplicationLoopback" da Microsoft.
//! - **Microfone** ([`ModoAudio::Microfone`]): captura normal do dispositivo de entrada
//!   padrão, entregue como faixa separada (outra [`CapturaAudio`]).
//!
//! Em todos os casos pedimos ao Windows o formato 48 kHz estéreo f32
//! (`AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM` faz o motor de áudio converter taxa e canais), e o
//! [`Montador`] fatia em blocos de 10 ms.
//!
//! Cada captura roda numa thread própria, em MTA, com prioridade "Pro Audio" do MMCSS, e é
//! acordada por evento do WASAPI (`AUDCLNT_STREAMFLAGS_EVENTCALLBACK`), não por timer.

use std::collections::HashMap;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    eCapture, eConsole, eRender, ActivateAudioInterfaceAsync, AudioSessionStateActive,
    AudioSessionStateExpired, IActivateAudioInterfaceAsyncOperation,
    IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl,
    IAudioCaptureClient, IAudioClient, IAudioSessionControl2, IAudioSessionManager2,
    IMMDeviceEnumerator, MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY,
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR, AUDCLNT_E_DEVICE_INVALIDATED,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, AUDIOCLIENT_ACTIVATION_PARAMS,
    AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
    AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, DEVICE_STATE_ACTIVE, PROCESS_LOOPBACK_MODE,
    PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
    WAVEFORMATEX, WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0,
};
use windows::Win32::Media::KernelStreaming::{
    SPEAKER_FRONT_LEFT, SPEAKER_FRONT_RIGHT, WAVE_FORMAT_EXTENSIBLE,
};
use windows::Win32::Media::Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{CoCreateInstance, BLOB, CLSCTX_ALL};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW,
    GetCurrentProcessId, WaitForSingleObject,
};
use windows::Win32::System::Variant::VT_BLOB;
use windows_core::{implement, Interface, Ref};

use crate::com::{
    agora_100ns, de_utf16, erro, garantir_mta, pwstr_para_string, ApartamentoMta, Contexto,
    Resultado,
};
use crate::fila::{Fila, Recebido};
use crate::montador::{BlocoPcm, Montador, CANAIS, DURACAO_BLOCO_100NS, TAXA};

/// De onde vem o áudio.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModoAudio {
    /// Tudo que toca na saída padrão (loopback do endpoint).
    Sistema,
    /// Só o processo `pid` e os processos filhos dele (ex.: um jogo; para navegadores e
    /// Spotify use o processo raiz, que o [`pid_por_nome`] já escolhe).
    ApenasProcesso { pid: u32 },
    /// Tudo menos o processo `pid` e os filhos dele.
    TudoMenosProcesso { pid: u32 },
    /// Tudo menos o próprio Bifrost (atalho para `TudoMenosProcesso` com o pid atual).
    TudoMenosBifrost,
    /// Microfone padrão (faixa separada).
    Microfone,
}

/// Um programa com sessão de áudio aberta.
#[derive(Clone, Debug)]
pub struct ProgramaComAudio {
    pub pid: u32,
    /// Executável, ex.: `spotify.exe`.
    pub nome: String,
    /// Nome que o programa deu à sessão (muitos deixam vazio).
    pub titulo_sessao: String,
    /// Está tocando agora (sessão ativa), e não só com a sessão aberta.
    pub tocando: bool,
}

/// Lista os programas com sessão de áudio em qualquer saída ativa (os que tocam primeiro).
///
/// Usa `IAudioSessionManager2` de cada endpoint de saída ativo. Sessões expiradas e a
/// sessão de "sons do sistema" (pid 0) ficam de fora.
// NÃO TESTADO NO WINDOWS
pub fn listar_programas_com_audio() -> Resultado<Vec<ProgramaComAudio>> {
    garantir_mta();
    let enumerador = criar_enumerador()?;
    let mut por_pid: HashMap<u32, ProgramaComAudio> = HashMap::new();
    // SEGURANÇA (este bloco): chamadas COM em objetos válidos; strings do COM são liberadas
    // com CoTaskMemFree em pwstr_para_string.
    unsafe {
        let dispositivos = enumerador
            .EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)
            .ctx("EnumAudioEndpoints")?;
        for d in 0..dispositivos
            .GetCount()
            .ctx("IMMDeviceCollection::GetCount")?
        {
            let Ok(dispositivo) = dispositivos.Item(d) else {
                continue;
            };
            let Ok(gerente) = dispositivo.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None)
            else {
                continue;
            };
            let Ok(sessoes) = gerente.GetSessionEnumerator() else {
                continue;
            };
            for i in 0..sessoes.GetCount().unwrap_or(0) {
                let Ok(controle) = sessoes.GetSession(i) else {
                    continue;
                };
                let Ok(controle2) = controle.cast::<IAudioSessionControl2>() else {
                    continue;
                };
                let estado = controle.GetState().unwrap_or(AudioSessionStateExpired);
                if estado == AudioSessionStateExpired {
                    continue;
                }
                // Sessões de vários processos devolvem AUDCLNT_S_NO_SINGLE_PROCESS (sucesso) e
                // um pid qualquer; aceitamos assim mesmo.
                let pid = controle2.GetProcessId().unwrap_or(0);
                if pid == 0 {
                    continue;
                }
                let titulo = controle
                    .GetDisplayName()
                    .map(|p| pwstr_para_string(p))
                    .unwrap_or_default();
                let tocando = estado == AudioSessionStateActive;
                por_pid
                    .entry(pid)
                    .and_modify(|p| {
                        p.tocando |= tocando;
                        if p.titulo_sessao.is_empty() {
                            p.titulo_sessao = titulo.clone();
                        }
                    })
                    .or_insert_with(|| ProgramaComAudio {
                        pid,
                        nome: crate::tela::nome_exe(pid).unwrap_or_default(),
                        titulo_sessao: titulo,
                        tocando,
                    });
            }
        }
    }
    let mut lista: Vec<_> = por_pid.into_values().collect();
    lista.sort_by(|a, b| {
        b.tocando
            .cmp(&a.tocando)
            .then_with(|| a.nome.to_lowercase().cmp(&b.nome.to_lowercase()))
    });
    Ok(lista)
}

/// Nome do executável de um processo (ex.: `discord.exe`).
pub fn nome_do_processo(pid: u32) -> Option<String> {
    crate::tela::nome_exe(pid)
}

/// Acha o processo "raiz" com esse nome de executável (sem diferenciar maiúsculas).
///
/// Programas como Spotify, Discord e navegadores abrem vários processos com o mesmo nome e o
/// som sai de um filho. Como o loopback por processo inclui a árvore inteira, escolhemos o
/// processo cujo pai NÃO tem o mesmo nome: ele cobre todos os filhos.
pub fn pid_por_nome(nome: &str) -> Option<u32> {
    let processos = listar_processos();
    let iguais: Vec<&(u32, u32, String)> = processos
        .iter()
        .filter(|p| p.2.eq_ignore_ascii_case(nome))
        .collect();
    let pids: Vec<u32> = iguais.iter().map(|p| p.0).collect();
    iguais
        .iter()
        .find(|p| !pids.contains(&p.1))
        .or(iguais.first())
        .map(|p| p.0)
}

/// (pid, pid do pai, executável) de todos os processos.
pub fn listar_processos() -> Vec<(u32, u32, String)> {
    let mut saida = Vec::new();
    // SEGURANÇA: snapshot próprio, fechado no fim; PROCESSENTRY32W com dwSize preenchido.
    unsafe {
        let Ok(foto) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return saida;
        };
        let mut entrada = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(foto, &mut entrada).is_ok() {
            loop {
                saida.push((
                    entrada.th32ProcessID,
                    entrada.th32ParentProcessID,
                    de_utf16(&entrada.szExeFile),
                ));
                if Process32NextW(foto, &mut entrada).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(foto);
    }
    saida
}

fn criar_enumerador() -> Resultado<IMMDeviceEnumerator> {
    // SEGURANÇA: CLSID e interface corretos; CoCreateInstance devolve referência própria.
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
        .ctx("CoCreateInstance(MMDeviceEnumerator)")
}

// ---------------------------------------------------------------------------------------------
// Captura
// ---------------------------------------------------------------------------------------------

/// Captura de áudio em andamento, numa thread própria. Para no `Drop`.
pub struct CapturaAudio {
    parar: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    fila: Arc<Fila<BlocoPcm>>,
    modo: ModoAudio,
}

impl CapturaAudio {
    /// Abre o dispositivo e começa a capturar. Volta só depois que o WASAPI aceitou o
    /// formato (erros de abertura aparecem aqui, não depois).
    pub fn iniciar(modo: ModoAudio) -> Resultado<CapturaAudio> {
        garantir_mta();
        let parar = Arc::new(AtomicBool::new(false));
        // 1 s de folga: se ninguém ler, descartamos os blocos mais antigos.
        let fila = Arc::new(Fila::nova(100));
        let (pronto_tx, pronto_rx) = mpsc::sync_channel::<Resultado<()>>(1);
        let p = parar.clone();
        let f = fila.clone();
        let thread = std::thread::Builder::new()
            .name("bifrost-audio".into())
            .spawn(move || thread_captura(modo, p, f, pronto_tx))
            .map_err(|e| erro(format!("não deu para criar a thread de áudio: {e}")))?;
        match pronto_rx.recv() {
            Ok(Ok(())) => Ok(CapturaAudio {
                parar,
                thread: Some(thread),
                fila,
                modo,
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = thread.join();
                Err(erro(
                    "a thread de áudio terminou antes de abrir o dispositivo",
                ))
            }
        }
    }

    /// Espera até `espera` pelo próximo bloco de 10 ms.
    pub fn proximo_bloco(&self, espera: Duration) -> Recebido<BlocoPcm> {
        self.fila.tirar(espera)
    }

    /// Modo usado.
    pub fn modo(&self) -> ModoAudio {
        self.modo
    }

    /// Blocos jogados fora porque ninguém leu a tempo.
    pub fn descartados(&self) -> u64 {
        self.fila.descartados()
    }
}

impl Drop for CapturaAudio {
    fn drop(&mut self) {
        self.parar.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        self.fila.fechar();
    }
}

/// Evento Win32 (auto-reset) fechado no Drop.
struct Evento(HANDLE);

impl Evento {
    fn novo() -> Resultado<Self> {
        // SEGURANÇA: evento anônimo, sem atributos de segurança; o handle é nosso.
        unsafe { CreateEventW(None, false, false, None) }
            .map(Evento)
            .ctx("CreateEventW")
    }
}

impl Drop for Evento {
    fn drop(&mut self) {
        // SEGURANÇA: handle criado por nós e fechado uma vez só.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Prioridade "Pro Audio" do MMCSS enquanto viver.
struct Mmcss(Option<HANDLE>);

impl Mmcss {
    fn entrar() -> Self {
        let mut indice = 0u32;
        // SEGURANÇA: nome de tarefa constante e ponteiro para variável local.
        Mmcss(
            unsafe { AvSetMmThreadCharacteristicsW(windows_core::w!("Pro Audio"), &mut indice) }
                .ok(),
        )
    }
}

impl Drop for Mmcss {
    fn drop(&mut self) {
        if let Some(h) = self.0 {
            // SEGURANÇA: handle devolvido pelo AvSetMmThreadCharacteristicsW nesta thread.
            let _ = unsafe { AvRevertMmThreadCharacteristics(h) };
        }
    }
}

fn thread_captura(
    modo: ModoAudio,
    parar: Arc<AtomicBool>,
    fila: Arc<Fila<BlocoPcm>>,
    pronto: SyncSender<Resultado<()>>,
) {
    // Ordem de declaração importa: o apartamento é o primeiro a ser criado e o último a cair.
    let _apartamento = match ApartamentoMta::entrar() {
        Ok(a) => a,
        Err(e) => {
            let _ = pronto.send(Err(e));
            return;
        }
    };
    let _mmcss = Mmcss::entrar();
    let mut montador = Montador::novo();
    let mut avisou = false;

    // Laço externo: reabre o dispositivo se ele sumir (fone trocado, saída padrão mudou).
    while !parar.load(Ordering::SeqCst) {
        let sessao = match Sessao::abrir(modo) {
            Ok(s) => s,
            Err(e) => {
                if !avisou {
                    let _ = pronto.send(Err(e));
                    return;
                }
                // Já estava rodando: espera um pouco e tenta de novo (o dispositivo novo pode
                // demorar a aparecer).
                std::thread::sleep(Duration::from_millis(300));
                continue;
            }
        };
        if !avisou {
            let _ = pronto.send(Ok(()));
            avisou = true;
        }
        match sessao.rodar(&parar, &mut montador, &fila) {
            Ok(()) => break, // pediram para parar
            Err(e) if e.causa.as_ref().map(|c| c.code()) == Some(AUDCLNT_E_DEVICE_INVALIDATED) => {
                continue
            }
            Err(_) => {
                std::thread::sleep(Duration::from_millis(300));
                continue;
            }
        }
    }
    fila.fechar();
}

/// Um IAudioClient aberto e já com `Start` chamado.
struct Sessao {
    // Ordem dos campos = ordem do Drop: para e solta o cliente antes de fechar o evento.
    cliente: IAudioClient,
    captura: IAudioCaptureClient,
    evento: Evento,
    loopback: bool,
}

impl Sessao {
    // NÃO TESTADO NO WINDOWS
    fn abrir(modo: ModoAudio) -> Resultado<Sessao> {
        let (cliente, loopback) = match modo {
            ModoAudio::Sistema => (cliente_endpoint(true)?, true),
            ModoAudio::Microfone => (cliente_endpoint(false)?, false),
            ModoAudio::ApenasProcesso { pid } => (
                cliente_processo(pid, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE)?,
                true,
            ),
            ModoAudio::TudoMenosProcesso { pid } => (
                cliente_processo(pid, PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE)?,
                true,
            ),
            ModoAudio::TudoMenosBifrost => {
                // SEGURANÇA: GetCurrentProcessId não tem pré-condições.
                let pid = unsafe { GetCurrentProcessId() };
                (
                    cliente_processo(pid, PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE)?,
                    true,
                )
            }
        };

        let formato = formato_48k_estereo_f32();
        let base = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
            | if loopback {
                AUDCLNT_STREAMFLAGS_LOOPBACK
            } else {
                0
            };
        // Tentativas, da preferida para a mais conservadora:
        // 1) conversão de formato com reamostragem de qualidade e buffer de 50 ms (no modo
        //    por evento a latência é o período do motor, ~10 ms; o buffer é só folga);
        // 2) exatamente como o exemplo oficial ApplicationLoopback (AUTOCONVERTPCM, duração 0);
        // 3) sem conversão nenhuma (o formato pedido precisa ser o do motor).
        // NÃO TESTADO NO WINDOWS: o dispositivo virtual de loopback por processo não tem
        // formato de mistura (GetMixFormat dá E_NOTIMPL) e aceita o formato pedido direto.
        let tentativas: [(u32, i64); 3] = [
            (
                base | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                500_000,
            ),
            (base | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, 0),
            (base, 0),
        ];
        let mut r = Ok(());
        for (flags, duracao_buffer) in tentativas {
            // SEGURANÇA: `formato` vive até o fim da função e começa com WAVEFORMATEX (repr C,
            // packed) como a API espera; o GUID de sessão é nulo (sessão padrão).
            r = unsafe {
                cliente.Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    flags,
                    duracao_buffer,
                    0,
                    &formato as *const WAVEFORMATEXTENSIBLE as *const WAVEFORMATEX,
                    None,
                )
            };
            if r.is_ok() {
                break;
            }
        }
        r.ctx("IAudioClient::Initialize (48 kHz estéreo f32)")?;

        let evento = Evento::novo()?;
        // SEGURANÇA: handle de evento válido e vivo enquanto a Sessao existir (campo evento).
        unsafe { cliente.SetEventHandle(evento.0) }.ctx("IAudioClient::SetEventHandle")?;
        // SEGURANÇA: chamada COM simples; devolve referência própria.
        let captura: IAudioCaptureClient =
            unsafe { cliente.GetService() }.ctx("GetService<IAudioCaptureClient>")?;
        // SEGURANÇA: cliente inicializado acima.
        unsafe { cliente.Start() }.ctx("IAudioClient::Start")?;
        Ok(Sessao {
            cliente,
            captura,
            evento,
            loopback,
        })
    }

    /// Lê até pedirem para parar (`Ok`) ou o dispositivo dar erro (`Err`).
    // NÃO TESTADO NO WINDOWS
    fn rodar(
        &self,
        parar: &AtomicBool,
        montador: &mut Montador,
        fila: &Fila<BlocoPcm>,
    ) -> Resultado<()> {
        let mut amostras: Vec<f32> = Vec::with_capacity(4800 * CANAIS);
        let mut emitir = |b: BlocoPcm| fila.empurrar(b);
        while !parar.load(Ordering::SeqCst) {
            // Acorda pelo evento do WASAPI. O tempo limite de 20 ms existe porque o loopback NÃO
            // sinaliza nada enquanto não toca som: é o que nos permite preencher silêncio.
            // SEGURANÇA: handle de evento válido (campo da própria Sessao).
            let acordou = unsafe { WaitForSingleObject(self.evento.0, 20) };
            if acordou == WAIT_OBJECT_0 {
                self.ler_pacotes(&mut amostras, montador, &mut emitir)?;
            } else if self.loopback {
                // Sem som tocando: mantém o fluxo contínuo com silêncio, 30 ms atrás do
                // relógio para não atropelar um pacote que esteja chegando.
                montador.preencher_silencio_ate(
                    agora_100ns() - 300_000,
                    3 * DURACAO_BLOCO_100NS,
                    &mut emitir,
                );
            }
        }
        // SEGURANÇA: cliente iniciado; Stop é idempotente.
        let _ = unsafe { self.cliente.Stop() };
        Ok(())
    }

    fn ler_pacotes(
        &self,
        amostras: &mut Vec<f32>,
        montador: &mut Montador,
        emitir: &mut impl FnMut(BlocoPcm),
    ) -> Resultado<()> {
        loop {
            // SEGURANÇA: chamada simples no cliente de captura válido.
            let tamanho = unsafe { self.captura.GetNextPacketSize() }.ctx("GetNextPacketSize")?;
            if tamanho == 0 {
                return Ok(());
            }
            let mut dados: *mut u8 = std::ptr::null_mut();
            let mut quadros = 0u32;
            let mut flags = 0u32;
            let mut qpc = 0u64;
            // SEGURANÇA: ponteiros de saída para variáveis locais. Entre GetBuffer e
            // ReleaseBuffer `dados` aponta para `quadros` × 8 bytes (2 canais × f32) do motor
            // de áudio; não guardamos o ponteiro depois do ReleaseBuffer.
            unsafe {
                self.captura
                    .GetBuffer(&mut dados, &mut quadros, &mut flags, None, Some(&mut qpc))
            }
            .ctx("IAudioCaptureClient::GetBuffer")?;
            let n = quadros as usize * CANAIS;
            amostras.clear();
            if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || dados.is_null() {
                amostras.resize(n, 0.0);
            } else {
                amostras.resize(n, 0.0);
                // SEGURANÇA: cópia byte a byte (sem exigir alinhamento de f32) de exatamente
                // n × 4 bytes, que é o tamanho do pacote no formato que pedimos.
                unsafe {
                    std::ptr::copy_nonoverlapping(dados, amostras.as_mut_ptr() as *mut u8, n * 4)
                };
            }
            // SEGURANÇA: devolve exatamente o que pegou.
            unsafe { self.captura.ReleaseBuffer(quadros) }
                .ctx("IAudioCaptureClient::ReleaseBuffer")?;

            // u64QPCPosition já vem em 100 ns. Se vier com erro ou zero, estimamos pelo relógio
            // atual menos a duração do pacote.
            let tempo = if qpc == 0 || flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 != 0 {
                agora_100ns() - quadros as i64 * 10_000_000 / TAXA as i64
            } else {
                qpc as i64
            };
            let descontinuo = flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0;
            montador.empurrar(amostras, tempo, descontinuo, emitir);
        }
    }
}

/// 48 kHz, 2 canais, float 32 bits, como WAVEFORMATEXTENSIBLE (o formato que o motor de
/// áudio usa internamente, então a conversão é a mínima possível).
fn formato_48k_estereo_f32() -> WAVEFORMATEXTENSIBLE {
    let bloco = (CANAIS * 4) as u16;
    WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
            nChannels: CANAIS as u16,
            nSamplesPerSec: TAXA,
            nAvgBytesPerSec: TAXA * bloco as u32,
            nBlockAlign: bloco,
            wBitsPerSample: 32,
            cbSize: (std::mem::size_of::<WAVEFORMATEXTENSIBLE>()
                - std::mem::size_of::<WAVEFORMATEX>()) as u16,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 {
            wValidBitsPerSample: 32,
        },
        dwChannelMask: SPEAKER_FRONT_LEFT | SPEAKER_FRONT_RIGHT,
        SubFormat: KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
    }
}

/// IAudioClient do dispositivo padrão: saída (para loopback) ou entrada (microfone).
fn cliente_endpoint(saida: bool) -> Resultado<IAudioClient> {
    let enumerador = criar_enumerador()?;
    // SEGURANÇA: chamadas COM simples em objetos válidos.
    unsafe {
        let dispositivo = enumerador
            .GetDefaultAudioEndpoint(if saida { eRender } else { eCapture }, eConsole)
            .ctx("GetDefaultAudioEndpoint")?;
        dispositivo
            .Activate::<IAudioClient>(CLSCTX_ALL, None)
            .ctx("IMMDevice::Activate<IAudioClient>")
    }
}

/// Handler de conclusão do `ActivateAudioInterfaceAsync`. O `#[implement]` do windows-rs já o
/// torna ágil (IAgileObject + marshaler livre), que é exigência dessa API: ela chama o
/// handler numa thread qualquer do sistema.
#[implement(IActivateAudioInterfaceCompletionHandler)]
struct AtivacaoConcluida {
    avisar: SyncSender<()>,
}

impl IActivateAudioInterfaceCompletionHandler_Impl for AtivacaoConcluida_Impl {
    fn ActivateCompleted(
        &self,
        _operacao: Ref<IActivateAudioInterfaceAsyncOperation>,
    ) -> windows_core::Result<()> {
        // Só avisamos; o resultado é lido na nossa thread com GetActivateResult (o objeto da
        // operação guarda o resultado), assim nenhum objeto COM troca de thread.
        let _ = self.avisar.try_send(());
        Ok(())
    }
}

/// IAudioClient de loopback por processo (Windows 10 2004+).
// NÃO TESTADO NO WINDOWS
fn cliente_processo(pid: u32, modo: PROCESS_LOOPBACK_MODE) -> Resultado<IAudioClient> {
    let parametros = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: modo,
            },
        },
    };
    // O PROPVARIANT do tipo VT_BLOB aponta para `parametros` na nossa pilha. ManuallyDrop é
    // obrigatório: o Drop do PROPVARIANT no windows-rs chama PropVariantClear, que tentaria
    // liberar com CoTaskMemFree uma memória que não veio do COM.
    let mut pv = ManuallyDrop::new(PROPVARIANT::default());
    // SEGURANÇA: escrevemos nos campos da união que correspondem ao VT_BLOB que declaramos.
    unsafe {
        let interno = &mut pv.Anonymous.Anonymous;
        interno.vt = VT_BLOB;
        interno.Anonymous.blob = BLOB {
            cbSize: std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
            pBlobData: &parametros as *const AUDIOCLIENT_ACTIVATION_PARAMS as *mut u8,
        };
    }

    let (tx, rx) = mpsc::sync_channel::<()>(1);
    let handler: IActivateAudioInterfaceCompletionHandler = AtivacaoConcluida { avisar: tx }.into();
    // SEGURANÇA: `pv` e `parametros` vivem até depois do recv abaixo, quando a ativação já
    // terminou e o sistema não lê mais os parâmetros.
    let operacao = unsafe {
        ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*pv as *const PROPVARIANT),
            &handler,
        )
    }
    .ctx("ActivateAudioInterfaceAsync(VAD\\Process_Loopback)")?;

    rx.recv_timeout(Duration::from_secs(5))
        .map_err(|_| erro("ActivateAudioInterfaceAsync não respondeu em 5 s"))?;

    let mut hr = windows_core::HRESULT(0);
    let mut interface: Option<windows_core::IUnknown> = None;
    // SEGURANÇA: ponteiros de saída locais; a operação já concluiu (o handler avisou).
    unsafe { operacao.GetActivateResult(&mut hr, &mut interface) }.ctx("GetActivateResult")?;
    hr.ok()
        .ctx("ativação do loopback por processo (pid inválido ou Windows antes do 2004?)")?;
    let cliente: IAudioClient = interface
        .ok_or_else(|| erro("ativação devolveu interface nula"))?
        .cast()
        .ctx("IUnknown -> IAudioClient")?;
    // Mantém `parametros` vivo até aqui de forma explícita.
    let _ = &parametros;
    Ok(cliente)
}
