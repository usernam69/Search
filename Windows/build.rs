// The icon, the version Windows shows in Properties, and the manifest that
// makes the app DPI-aware, all linked into Search.exe.
fn main() {
    println!("cargo:rerun-if-changed=res/Search.rc");
    println!("cargo:rerun-if-changed=res/Search.manifest");
    println!("cargo:rerun-if-changed=res/search.ico");
    embed_resource::compile("res/Search.rc", embed_resource::NONE)
        .manifest_required()
        .unwrap();
}
