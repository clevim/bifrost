# Bifrost v2

Transmissão de tela, câmera e áudio do sistema, app nativo em Rust (Linux e Windows),
P2P sem porta aberta, com repasse leve no homelab e árvore de espectadores.

O servidor desta versão está em https://frost.clevs.dev.br. O Bifrost antigo (Node, em
`/DATA/heimdal`) continua rodando no homelab.

## Organização

| Crate | O que faz |
| --- | --- |
| `bifrost-core` | protocolo de sinalização, cifra ponta a ponta, assinatura e árvore de espectadores |
| `bifrost-server` | salas, convites, login pelo Cloudflare Access, sinalização e repasse (str0m) |
| `bifrost-capture` | tela e câmera (portal + PipeWire no Linux, WGC no Windows) |
| `bifrost-audio` | áudio do sistema e por programa (PipeWire / WASAPI de processo) |
| `bifrost-media` | codificação por hardware (GStreamer VA-API/NVENC/QSV, Media Foundation) e envio por str0m (`Transmissor`: N espectadores P2P) |
| `bifrost-sinal` | lado do app na sinalização: API das salas, WebSocket e o `Emissor` que liga o servidor ao `Transmissor` |
| `bifrost-fx` | partículas reativas ao mouse na GPU (wgpu) |
| `bifrost-app` | o app (iced + wgpu) |
| `bifrost-prova` | provas de risco da etapa 0 |
| `web/` | página de quem assiste pelo navegador |
