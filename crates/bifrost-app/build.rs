fn main() {
    embed_resource::compile("../../packaging/windows/bifrost.rc", embed_resource::NONE)
        .manifest_optional()
        .expect("o ícone do Bifrost.exe");
}
