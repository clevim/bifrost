//! Erros, inicialização do COM e relógio.

use std::fmt;
use std::sync::Once;

use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

/// Erro desta crate: onde falhou e, quando veio do Windows, o HRESULT original.
#[derive(Debug)]
pub struct Erro {
    /// O que estávamos fazendo (nome da chamada ou etapa).
    pub onde: String,
    /// Erro do Windows, se houver (tem o HRESULT e a mensagem do sistema).
    pub causa: Option<windows_core::Error>,
}

impl fmt::Display for Erro {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.causa {
            Some(c) => write!(
                f,
                "{}: {} (HRESULT 0x{:08X})",
                self.onde,
                c.message(),
                c.code().0 as u32
            ),
            None => write!(f, "{}", self.onde),
        }
    }
}

impl std::error::Error for Erro {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.causa.as_ref().map(|c| c as _)
    }
}

/// Resultado desta crate.
pub type Resultado<T> = Result<T, Erro>;

pub(crate) fn erro(onde: impl Into<String>) -> Erro {
    Erro {
        onde: onde.into(),
        causa: None,
    }
}

/// Acrescenta "onde" a um `windows_core::Result`.
pub(crate) trait Contexto<T> {
    fn ctx(self, onde: &str) -> Resultado<T>;
}

impl<T> Contexto<T> for windows_core::Result<T> {
    fn ctx(self, onde: &str) -> Resultado<T> {
        self.map_err(|e| Erro {
            onde: onde.to_string(),
            causa: Some(e),
        })
    }
}

static MTA: Once = Once::new();

/// Garante que o apartamento multithread (MTA) do COM existe pelo resto do processo.
///
/// Usa `CoIncrementMTAUsage` (via `windows_core::init_mta`): não muda o apartamento da thread
/// que chama, só faz com que threads "sem COM" sejam tratadas como MTA implícito. É o que a
/// Microsoft recomenda para bibliotecas que não controlam as threads de quem as usa.
pub fn garantir_mta() {
    MTA.call_once(|| {
        // Se falhar (só em situações muito anormais), as chamadas COM seguintes vão falhar com
        // CO_E_NOTINITIALIZED e o erro aparece lá, com contexto.
        let _ = windows_core::init_mta();
    });
}

/// Inicializa COM como MTA numa thread nossa e desfaz no `Drop`.
///
/// Usado nas threads que esta crate cria (captura de áudio). Todo objeto COM criado na thread
/// precisa ser solto antes deste guarda: declare-o primeiro (as variáveis caem na ordem
/// inversa da declaração).
pub(crate) struct ApartamentoMta {
    inicializou: bool,
}

impl ApartamentoMta {
    pub(crate) fn entrar() -> Resultado<Self> {
        // SEGURANÇA: CoInitializeEx só mexe no estado COM da thread atual. S_FALSE (já era MTA)
        // também conta como sucesso e também precisa do CoUninitialize correspondente.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        hr.ok().ctx("CoInitializeEx(MTA)")?;
        Ok(Self { inicializou: true })
    }
}

impl Drop for ApartamentoMta {
    fn drop(&mut self) {
        if self.inicializou {
            // SEGURANÇA: pareado com o CoInitializeEx bem-sucedido acima, na mesma thread
            // (o guarda não é Send porque é criado e solto dentro da própria thread).
            unsafe { CoUninitialize() };
        }
    }
}

fn frequencia_qpc() -> i64 {
    use std::sync::OnceLock;
    static FREQ: OnceLock<i64> = OnceLock::new();
    *FREQ.get_or_init(|| {
        let mut f = 0i64;
        // SEGURANÇA: ponteiro para variável local válida. No Windows XP+ nunca falha.
        let _ = unsafe { QueryPerformanceFrequency(&mut f) };
        f.max(1)
    })
}

/// Agora, no relógio do QueryPerformanceCounter, em unidades de 100 ns.
///
/// É o mesmo relógio de `Direct3D11CaptureFrame.SystemRelativeTime` e do `u64QPCPosition` do
/// WASAPI, então dá para alinhar áudio e vídeo comparando os números direto.
pub fn agora_100ns() -> i64 {
    let mut c = 0i64;
    // SEGURANÇA: ponteiro para variável local válida.
    let _ = unsafe { QueryPerformanceCounter(&mut c) };
    (c as i128 * 10_000_000 / frequencia_qpc() as i128) as i64
}

/// Agora em nanossegundos, no mesmo relógio de [`agora_100ns`].
pub fn agora_ns() -> u64 {
    agora_100ns().max(0) as u64 * 100
}

/// Converte texto UTF-16 terminado em zero (de um buffer fixo) para `String`.
pub(crate) fn de_utf16(buf: &[u16]) -> String {
    let fim = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..fim])
}

/// Lê um `PWSTR` alocado pelo COM (CoTaskMemAlloc) e libera a memória.
///
/// # Segurança
/// `p` precisa ser nulo ou ter vindo de CoTaskMemAlloc e não ser usado depois.
pub(crate) unsafe fn pwstr_para_string(p: windows_core::PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    // SEGURANÇA: o chamador garante que é um PWSTR válido terminado em zero.
    let s = unsafe { p.to_string() }.unwrap_or_default();
    // SEGURANÇA: memória alocada pelo COM, liberada uma vez só.
    unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as _)) };
    s
}
