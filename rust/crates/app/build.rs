//! Gives `houki.exe` its icon and name in Explorer, the taskbar and the volume mixer.

fn main() {
    println!("cargo:rerun-if-changed=assets/houki.rc");
    println!("cargo:rerun-if-changed=assets/houki.ico");
    embed_resource::compile_for("assets/houki.rc", ["houki"], embed_resource::NONE)
        .manifest_optional()
        .expect("compile the Houki icon resource");
}
