fn main() {
    println!("cargo:rerun-if-changed=assets/rustimgview.rc");
    println!("cargo:rerun-if-changed=assets/icons/out");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile("assets/rustimgview.rc", embed_resource::NONE).manifest_optional().unwrap();
    }
}
