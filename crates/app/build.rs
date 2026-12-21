//! Embeds the application icon into the exe. `embed-resource` itself checks the target: outside
//! Windows it does nothing, so no `cfg` is needed here.

fn main() {
    println!("cargo:rerun-if-changed=resources/app.rc");
    println!("cargo:rerun-if-changed=resources/tubruk.ico");
    embed_resource::compile("resources/app.rc", embed_resource::NONE).manifest_optional().unwrap();
}
