fn main() {
    let out = std::env::var("OUT_DIR").unwrap();
    let target = std::env::var("TARGET").unwrap();
    println!("cargo:rerun-if-changed=host/blackbebe_host.c");
    let profile_dir = std::path::Path::new(&out).ancestors().nth(3).unwrap().to_path_buf();
    let mut cl = cc::windows_registry::find(&target, "cl.exe").expect("the MSVC compiler (cl.exe)");
    let status = cl
        .args(["/nologo", "/O2", "/MD", "/W4", "/WX", "host/blackbebe_host.c"])
        .arg(format!("/Fe:{}", profile_dir.join("blackbebe.exe").display()))
        .arg(format!("/Fo:{out}/"))
        .args(["/link", "/SUBSYSTEM:CONSOLE"])
        .status()
        .expect("cl.exe runs");
    assert!(status.success(), "blackbebe.exe did not build");
}
