//! Lista o que o KWin deixa capturar, fotografa e abre a primeira tela. Só no KDE, e com um
//! `.desktop` que aponte para este executável (veja `kwin.rs`).

#[cfg(target_os = "linux")]
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    use bifrost_capture::kwin;
    let v = kwin::listar()?;
    for o in &v {
        match kwin::miniatura(&o.alvo, 480).await {
            Ok(m) => println!("{o:?} miniatura {}×{}", m.largura, m.altura),
            Err(e) => println!("{o:?} sem miniatura: {e}"),
        }
    }
    for o in [v.first(), v.last()].into_iter().flatten() {
        let s = kwin::abrir(&o.alvo)?;
        s.fd()?;
        println!("aberta {:?}: nó {} {:?}", o.alvo, s.no, s.tamanho);
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn main() {}
