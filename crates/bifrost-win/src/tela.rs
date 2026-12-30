//! Captura de tela com Windows.Graphics.Capture (WGC).
//!
//! Fluxo:
//! 1. `IGraphicsCaptureItemInterop::CreateForMonitor/CreateForWindow` cria o
//!    `GraphicsCaptureItem` a partir de um HMONITOR/HWND (é a forma de apps Win32 sem o
//!    seletor do sistema).
//! 2. `Direct3D11CaptureFramePool::CreateFreeThreaded` cria o pool de quadros. A versão
//!    "FreeThreaded" dispara `FrameArrived` numa thread do pool do Windows, sem precisar de
//!    DispatcherQueue nem de laço de mensagens. Isso é o que faz a captura continuar com o
//!    Bifrost minimizado: não existe timer nem janela nossa no caminho.
//! 3. A cada `FrameArrived`: `TryGetNextFrame`, pegamos a textura D3D11 do quadro, copiamos
//!    na GPU (`CopyResource`, sem passar pela CPU) para uma textura nossa e devolvemos o
//!    quadro ao pool na hora. Assim o pool (só 2 ou 3 buffers) nunca fica sem buffer mesmo
//!    que o encoder atrase, e quem consome pode segurar o [`Quadro`] o tempo que precisar.
//!
//! Observação: o WGC só entrega quadro quando algo muda na tela. Tela parada = nenhum
//! quadro (é economia, não travamento). Quem transmite deve repetir o último quadro se
//! precisar de taxa mínima.

use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureAccess, GraphicsCaptureAccessKind,
    GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Texture2D, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, MonitorFromPoint, HDC, HMONITOR, MONITORINFO,
    MONITORINFOEXW, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetAncestor, GetWindowLongPtrW, GetWindowTextW, GetWindowThreadProcessId,
    IsIconic, IsWindowVisible, GA_ROOT, GWL_EXSTYLE, MONITORINFOF_PRIMARY, WS_EX_TOOLWINDOW,
};
use windows_core::{Interface, BOOL, PWSTR};

use crate::com::{de_utf16, erro, garantir_mta, Contexto, Resultado};
use crate::fila::{Fila, Recebido};
use crate::gpu::Gpu;

/// Um monitor ligado.
#[derive(Clone, Debug)]
pub struct Monitor {
    /// HMONITOR como número (válido enquanto a configuração de telas não mudar).
    pub id: isize,
    /// Nome do dispositivo, ex.: `\\.\DISPLAY1`.
    pub nome: String,
    /// Posição e tamanho na área de trabalho virtual, em pixels físicos.
    pub x: i32,
    pub y: i32,
    pub largura: i32,
    pub altura: i32,
    /// É o monitor principal.
    pub principal: bool,
}

/// Uma janela que dá para capturar.
#[derive(Clone, Debug)]
pub struct Janela {
    /// HWND como número.
    pub id: isize,
    pub titulo: String,
    /// Processo dono da janela.
    pub pid: u32,
    /// Nome do executável (ex.: `chrome.exe`), vazio se o Windows não deixou ler.
    pub programa: String,
    /// Está minimizada agora (o WGC não entrega quadros de janela minimizada).
    pub minimizada: bool,
}

/// O que capturar.
#[derive(Clone, Copy, Debug)]
pub enum AlvoTela {
    /// O monitor principal.
    MonitorPrincipal,
    /// Um monitor de [`listar_monitores`].
    Monitor(isize),
    /// Uma janela de [`listar_janelas`].
    Janela(isize),
}

/// Opções da captura de tela.
#[derive(Clone, Debug)]
pub struct OpcoesTela {
    /// Desenhar o cursor no quadro.
    pub cursor: bool,
    /// Manter a borda amarela do Windows. `false` tenta tirar (Windows 11; no 10 a borda fica).
    pub borda: bool,
    /// Intervalo mínimo entre quadros (limita fps). Só Windows 11 24H2+; ignorado antes.
    pub intervalo_minimo: Option<Duration>,
    /// Quantos quadros podem esperar na fila antes de descartarmos o mais antigo.
    pub fila: usize,
}

impl Default for OpcoesTela {
    fn default() -> Self {
        Self {
            cursor: true,
            borda: false,
            intervalo_minimo: None,
            fila: 3,
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Listagens
// ---------------------------------------------------------------------------------------------

/// Lista os monitores ligados, o principal primeiro.
pub fn listar_monitores() -> Resultado<Vec<Monitor>> {
    unsafe extern "system" fn cada(monitor: HMONITOR, _: HDC, _: *mut RECT, dados: LPARAM) -> BOOL {
        // SEGURANÇA: `dados` é o &mut Vec que passamos logo abaixo; o EnumDisplayMonitors é
        // síncrono, então o Vec continua vivo durante todas as chamadas.
        let lista = unsafe { &mut *(dados.0 as *mut Vec<Monitor>) };
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        // SEGURANÇA: MONITORINFOEXW começa com MONITORINFO e cbSize informa o tamanho maior.
        if unsafe {
            GetMonitorInfoW(
                monitor,
                &mut info as *mut MONITORINFOEXW as *mut MONITORINFO,
            )
        }
        .as_bool()
        {
            let r = info.monitorInfo.rcMonitor;
            lista.push(Monitor {
                id: monitor.0 as isize,
                nome: de_utf16(&info.szDevice),
                x: r.left,
                y: r.top,
                largura: r.right - r.left,
                altura: r.bottom - r.top,
                principal: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
            });
        }
        BOOL(1)
    }
    let mut lista: Vec<Monitor> = Vec::new();
    // SEGURANÇA: callback acima + ponteiro para `lista`, que vive até o fim da função.
    let ok = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(cada),
            LPARAM(&mut lista as *mut _ as isize),
        )
    };
    if !ok.as_bool() {
        return Err(erro("EnumDisplayMonitors falhou"));
    }
    lista.sort_by_key(|m| !m.principal);
    Ok(lista)
}

/// Lista as janelas de nível superior visíveis, com título, que não são do próprio Bifrost.
///
/// Segue o mesmo filtro que o seletor do Windows usa: visível, raiz, não "tool window" e não
/// "cloaked" (janelas de apps UWP suspensos e de outras áreas de trabalho virtuais ficam
/// invisíveis mas "visíveis" para a API antiga).
pub fn listar_janelas() -> Resultado<Vec<Janela>> {
    unsafe extern "system" fn cada(hwnd: HWND, dados: LPARAM) -> BOOL {
        // SEGURANÇA: `dados` é o &mut Vec passado abaixo; EnumWindows é síncrono.
        let lista = unsafe { &mut *(dados.0 as *mut Vec<Janela>) };
        // SEGURANÇA: todas são consultas simples sobre um HWND que o próprio Windows nos deu.
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() || GetAncestor(hwnd, GA_ROOT) != hwnd {
                return BOOL(1);
            }
            let estilo_ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            if estilo_ex & WS_EX_TOOLWINDOW.0 != 0 {
                return BOOL(1);
            }
            let mut oculta: u32 = 0;
            let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut oculta as *mut u32 as _, 4);
            if oculta != 0 {
                return BOOL(1);
            }
            let mut buf = [0u16; 512];
            let n = GetWindowTextW(hwnd, &mut buf);
            if n <= 0 {
                return BOOL(1);
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == GetCurrentProcessId() {
                return BOOL(1);
            }
            lista.push(Janela {
                id: hwnd.0 as isize,
                titulo: String::from_utf16_lossy(&buf[..n as usize]),
                pid,
                programa: nome_exe(pid).unwrap_or_default(),
                minimizada: IsIconic(hwnd).as_bool(),
            });
        }
        BOOL(1)
    }
    let mut lista: Vec<Janela> = Vec::new();
    // SEGURANÇA: callback acima + ponteiro para `lista`, viva até o fim da função.
    unsafe { EnumWindows(Some(cada), LPARAM(&mut lista as *mut _ as isize)) }.ctx("EnumWindows")?;
    Ok(lista)
}

/// Nome do executável de um processo (só o arquivo, ex.: `spotify.exe`).
pub(crate) fn nome_exe(pid: u32) -> Option<String> {
    // SEGURANÇA: OpenProcess com o direito mínimo; o handle é fechado logo abaixo.
    let processo = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buf = [0u16; 1024];
    let mut tam = buf.len() as u32;
    // SEGURANÇA: buffer local e tamanho correto em caracteres.
    let r = unsafe {
        QueryFullProcessImageNameW(
            processo,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut tam,
        )
    };
    // SEGURANÇA: handle válido que é nosso.
    let _ = unsafe { CloseHandle(processo) };
    r.ok()?;
    let caminho = String::from_utf16_lossy(&buf[..tam as usize]);
    Some(
        caminho
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or(&caminho)
            .to_string(),
    )
}

// ---------------------------------------------------------------------------------------------
// Quadros
// ---------------------------------------------------------------------------------------------

/// Texturas BGRA nossas, recicladas entre quadros para não alocar memória de vídeo a cada
/// quadro.
struct Reserva {
    livres: Mutex<Vec<ID3D11Texture2D>>,
    /// Descrição atual (muda quando a janela é redimensionada).
    desc: Mutex<D3D11_TEXTURE2D_DESC>,
}

impl Reserva {
    fn obter(&self, gpu: &Gpu, desc: D3D11_TEXTURE2D_DESC) -> Resultado<ID3D11Texture2D> {
        {
            let mut atual = self.desc.lock().unwrap_or_else(|e| e.into_inner());
            if atual.Width != desc.Width
                || atual.Height != desc.Height
                || atual.Format != desc.Format
            {
                *atual = desc;
                self.livres
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear();
            }
        }
        if let Some(t) = self.livres.lock().unwrap_or_else(|e| e.into_inner()).pop() {
            return Ok(t);
        }
        let mut t = None;
        // SEGURANÇA: descrição válida (copiada da textura do WGC) e ponteiro de saída local.
        unsafe { gpu.dispositivo.CreateTexture2D(&desc, None, Some(&mut t)) }
            .ctx("CreateTexture2D (cópia do quadro)")?;
        t.ok_or_else(|| erro("CreateTexture2D não devolveu textura"))
    }

    fn devolver(&self, t: ID3D11Texture2D, largura: u32, altura: u32) {
        let atual = self.desc.lock().unwrap_or_else(|e| e.into_inner());
        let mut livres = self.livres.lock().unwrap_or_else(|e| e.into_inner());
        if atual.Width == largura && atual.Height == altura && livres.len() < 8 {
            livres.push(t);
        }
    }
}

/// Um quadro capturado, na GPU (textura `DXGI_FORMAT_B8G8R8A8_UNORM`).
///
/// A textura pode ser maior que a imagem (o pool do WGC só cresce em passos); o conteúdo
/// útil fica no canto superior esquerdo, com [`largura`](Quadro::largura) × [`altura`](Quadro::altura).
/// Ao soltar o quadro a textura volta para a reserva.
pub struct Quadro {
    textura: Option<ID3D11Texture2D>,
    largura: u32,
    altura: u32,
    tam_textura: (u32, u32),
    tempo_100ns: i64,
    reserva: Arc<Reserva>,
}

impl Quadro {
    /// Textura D3D11 (no dispositivo da [`Gpu`] usada na captura).
    pub fn textura(&self) -> &ID3D11Texture2D {
        self.textura.as_ref().expect("textura presente até o Drop")
    }
    /// Largura útil em pixels.
    pub fn largura(&self) -> u32 {
        self.largura
    }
    /// Altura útil em pixels.
    pub fn altura(&self) -> u32 {
        self.altura
    }
    /// Quando o quadro foi composto, em 100 ns no relógio do QueryPerformanceCounter
    /// (`SystemRelativeTime` do WGC).
    pub fn tempo_100ns(&self) -> i64 {
        self.tempo_100ns
    }
    /// O mesmo instante em nanossegundos (unidade usada pelas crates do Linux).
    pub fn ts_ns(&self) -> u64 {
        self.tempo_100ns.max(0) as u64 * 100
    }
}

impl Drop for Quadro {
    fn drop(&mut self) {
        if let Some(t) = self.textura.take() {
            self.reserva
                .devolver(t, self.tam_textura.0, self.tam_textura.1);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Captura
// ---------------------------------------------------------------------------------------------

/// Captura de um monitor ou janela em andamento. Para tudo no `Drop`.
pub struct CapturaTela {
    gpu: Gpu,
    item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    sessao: GraphicsCaptureSession,
    token_quadro: i64,
    token_fechou: i64,
    fila: Arc<Fila<Quadro>>,
}

/// Tudo que o handler de `FrameArrived` usa. Fica num `Arc` dentro da closure.
struct EstadoHandler {
    gpu: Gpu,
    dispositivo_winrt: IDirect3DDevice,
    tamanho_pool: Mutex<SizeInt32>,
    reserva: Arc<Reserva>,
    fila: Arc<Fila<Quadro>>,
}

// SEGURANÇA: IDirect3DDevice criado por CreateDirect3D11DeviceFromDXGIDevice é ágil (o
// próprio WGC o usa a partir das threads do pool), e o dispositivo D3D11 por baixo está com
// proteção multithread ligada (Gpu::nova). Os demais campos já são Send + Sync.
unsafe impl Send for EstadoHandler {}
unsafe impl Sync for EstadoHandler {}

const BUFFERS_POOL: i32 = 2;
const FORMATO: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;

impl CapturaTela {
    /// Começa a capturar `alvo` usando o dispositivo de `gpu`.
    // NÃO TESTADO NO WINDOWS
    pub fn iniciar(gpu: &Gpu, alvo: AlvoTela, opcoes: OpcoesTela) -> Resultado<CapturaTela> {
        garantir_mta();
        if !GraphicsCaptureSession::IsSupported().unwrap_or(false) {
            return Err(erro(
                "Windows.Graphics.Capture não é suportado neste Windows (precisa do 10 1903+)",
            ));
        }
        let item = criar_item(alvo)?;
        let dispositivo_winrt = dispositivo_winrt(gpu)?;
        let tamanho = item.Size().ctx("GraphicsCaptureItem::Size")?;

        // CreateFreeThreaded: FrameArrived chega numa thread do pool do Windows (MTA), sem
        // DispatcherQueue. 2 buffers bastam porque devolvemos cada quadro logo após a cópia.
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &dispositivo_winrt,
            FORMATO,
            BUFFERS_POOL,
            tamanho,
        )
        .ctx("Direct3D11CaptureFramePool::CreateFreeThreaded")?;
        let sessao = pool
            .CreateCaptureSession(&item)
            .ctx("CreateCaptureSession")?;

        // Opcionais: cada um depende da versão do Windows; se não existir, seguimos sem.
        let _ = sessao.SetIsCursorCaptureEnabled(opcoes.cursor); // Windows 10 2004+
        if !opcoes.borda {
            pedir_acesso_sem_borda();
            let _ = sessao.SetIsBorderRequired(false); // Windows 11 (no 10 falha e a borda fica)
        }
        if let Some(i) = opcoes.intervalo_minimo {
            // Windows 11 24H2+.
            let _ = sessao.SetMinUpdateInterval(TimeSpan {
                duration: (i.as_nanos() / 100) as i64,
            });
        }

        let fila = Arc::new(Fila::nova(opcoes.fila));
        let reserva = Arc::new(Reserva {
            livres: Mutex::new(Vec::new()),
            desc: Mutex::new(D3D11_TEXTURE2D_DESC::default()),
        });
        let estado = Arc::new(EstadoHandler {
            gpu: gpu.clone(),
            dispositivo_winrt,
            tamanho_pool: Mutex::new(tamanho),
            reserva,
            fila: fila.clone(),
        });

        let e = estado.clone();
        let token_quadro = pool
            .FrameArrived(&TypedEventHandler::<
                Direct3D11CaptureFramePool,
                windows_core::IInspectable,
            >::new(move |pool, _| {
                if let Some(pool) = pool.as_ref() {
                    // Erro num quadro não pode derrubar a captura: só pulamos esse quadro.
                    let _ = quadro_chegou(&e, pool);
                }
                Ok(())
            }))
            .ctx("FrameArrived")?;

        let f = fila.clone();
        let token_fechou = item
            .Closed(&TypedEventHandler::<
                GraphicsCaptureItem,
                windows_core::IInspectable,
            >::new(move |_, _| {
                // Janela fechada ou monitor desligado: fim do fluxo.
                f.fechar();
                Ok(())
            }))
            .ctx("GraphicsCaptureItem::Closed")?;

        sessao
            .StartCapture()
            .ctx("GraphicsCaptureSession::StartCapture")?;

        Ok(CapturaTela {
            gpu: gpu.clone(),
            item,
            pool,
            sessao,
            token_quadro,
            token_fechou,
            fila,
        })
    }

    /// Espera até `espera` pelo próximo quadro.
    pub fn proximo_quadro(&self, espera: Duration) -> Recebido<Quadro> {
        self.fila.tirar(espera)
    }

    /// A [`Gpu`] dos quadros (passe-a para o [`crate::Codificador`]).
    pub fn gpu(&self) -> &Gpu {
        &self.gpu
    }

    /// Tamanho atual do alvo.
    pub fn tamanho(&self) -> (u32, u32) {
        self.item
            .Size()
            .map(|s| (s.Width.max(0) as u32, s.Height.max(0) as u32))
            .unwrap_or((0, 0))
    }

    /// Quantos quadros foram jogados fora porque ninguém leu a tempo.
    pub fn descartados(&self) -> u64 {
        self.fila.descartados()
    }

    /// O alvo sumiu (janela fechada) ou a captura foi parada.
    pub fn encerrada(&self) -> bool {
        self.fila.fechada()
    }
}

impl Drop for CapturaTela {
    fn drop(&mut self) {
        // Ordem: tira os handlers (para nenhum quadro novo chegar), fecha a sessão (para de
        // capturar e tira a borda), fecha o pool (libera os buffers na GPU) e fecha a fila.
        let _ = self.pool.RemoveFrameArrived(self.token_quadro);
        let _ = self.item.RemoveClosed(self.token_fechou);
        let _ = self.sessao.Close();
        let _ = self.pool.Close();
        self.fila.fechar();
    }
}

/// Handler de cada quadro. Roda numa thread do pool do Windows.
// NÃO TESTADO NO WINDOWS
fn quadro_chegou(e: &EstadoHandler, pool: &Direct3D11CaptureFramePool) -> Resultado<()> {
    // Pode chegar mais de um quadro entre eventos; pegamos só o que tiver (normalmente 1).
    let quadro = pool.TryGetNextFrame().ctx("TryGetNextFrame")?;
    let conteudo = quadro.ContentSize().ctx("ContentSize")?;
    let tempo = quadro
        .SystemRelativeTime()
        .ctx("SystemRelativeTime")?
        .duration;
    let superficie = quadro.Surface().ctx("Surface")?;
    let acesso: IDirect3DDxgiInterfaceAccess = superficie
        .cast()
        .ctx("IDirect3DSurface -> IDirect3DDxgiInterfaceAccess")?;
    // SEGURANÇA: GetInterface devolve a textura D3D11 por trás da superfície WinRT, com
    // referência própria (o windows-rs solta no Drop).
    let origem: ID3D11Texture2D =
        unsafe { acesso.GetInterface() }.ctx("GetInterface<ID3D11Texture2D>")?;

    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SEGURANÇA: só lê a descrição da textura válida.
    unsafe { origem.GetDesc(&mut desc) };
    // Nossa cópia: mesma forma, mas utilizável como entrada do conversor de vídeo e shaders.
    desc.BindFlags = (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32;
    desc.MiscFlags = 0;
    desc.CPUAccessFlags = 0;
    desc.Usage = D3D11_USAGE_DEFAULT;
    desc.MipLevels = 1;
    desc.ArraySize = 1;
    let destino = e.reserva.obter(&e.gpu, desc)?;
    // SEGURANÇA: as duas texturas têm o mesmo tamanho e formato e estão no mesmo dispositivo;
    // o contexto imediato está protegido para uso por várias threads.
    unsafe { e.gpu.contexto.CopyResource(&destino, &origem) };
    drop(origem);
    drop(acesso);
    drop(superficie);
    // Devolve o buffer ao pool já (a cópia foi enfileirada antes no mesmo contexto).
    let _ = quadro.Close();

    // Janela redimensionada: recria o pool no tamanho novo (é o que o exemplo oficial faz).
    {
        let mut tam = e.tamanho_pool.lock().unwrap_or_else(|p| p.into_inner());
        if conteudo.Width != tam.Width || conteudo.Height != tam.Height {
            if conteudo.Width > 0 && conteudo.Height > 0 {
                pool.Recreate(&e.dispositivo_winrt, FORMATO, BUFFERS_POOL, conteudo)
                    .ctx("Recreate")?;
            }
            *tam = conteudo;
        }
    }

    let largura = (conteudo.Width.max(0) as u32).min(desc.Width);
    let altura = (conteudo.Height.max(0) as u32).min(desc.Height);
    if largura == 0 || altura == 0 {
        return Ok(());
    }
    e.fila.empurrar(Quadro {
        textura: Some(destino),
        largura,
        altura,
        tam_textura: (desc.Width, desc.Height),
        tempo_100ns: tempo,
        reserva: e.reserva.clone(),
    });
    Ok(())
}

fn criar_item(alvo: AlvoTela) -> Resultado<GraphicsCaptureItem> {
    let interop = windows_core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
        .ctx("fábrica de GraphicsCaptureItem (IGraphicsCaptureItemInterop)")?;
    match alvo {
        AlvoTela::MonitorPrincipal => {
            // SEGURANÇA: consulta simples; MONITOR_DEFAULTTOPRIMARY sempre devolve um monitor.
            let m = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
            // SEGURANÇA: HMONITOR válido vindo do próprio sistema.
            unsafe { interop.CreateForMonitor(m) }.ctx("CreateForMonitor")
        }
        AlvoTela::Monitor(id) => {
            // SEGURANÇA: se o HMONITOR não for mais válido, a chamada devolve erro (não UB).
            unsafe { interop.CreateForMonitor(HMONITOR(id as _)) }.ctx("CreateForMonitor")
        }
        AlvoTela::Janela(id) => {
            // SEGURANÇA: HWND inválido gera erro na chamada, não acesso indevido.
            unsafe { interop.CreateForWindow(HWND(id as _)) }.ctx("CreateForWindow")
        }
    }
}

/// Embrulha o dispositivo D3D11 no `IDirect3DDevice` do WinRT que o WGC exige.
fn dispositivo_winrt(gpu: &Gpu) -> Resultado<IDirect3DDevice> {
    let dxgi: IDXGIDevice = gpu.dispositivo.cast().ctx("ID3D11Device -> IDXGIDevice")?;
    // SEGURANÇA: passa um IDXGIDevice válido; devolve um IInspectable com referência própria.
    let insp = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
        .ctx("CreateDirect3D11DeviceFromDXGIDevice")?;
    insp.cast().ctx("IInspectable -> IDirect3DDevice")
}

/// No Windows 11, tirar a borda pede permissão "Borderless". Para app Win32 não empacotado
/// o sistema concede na hora; no Windows 10 a classe não existe e a chamada só falha.
// NÃO TESTADO NO WINDOWS
fn pedir_acesso_sem_borda() {
    static UMA_VEZ: Once = Once::new();
    UMA_VEZ.call_once(|| {
        if let Ok(op) =
            GraphicsCaptureAccess::RequestAccessAsync(GraphicsCaptureAccessKind::Borderless)
        {
            // `join` bloqueia esta thread até a resposta (rápida). Estamos em MTA, então
            // bloquear não impede a operação de terminar.
            let _ = op.join();
        }
    });
}
