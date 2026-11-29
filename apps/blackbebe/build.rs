fn main() {
    let out = std::env::var("OUT_DIR").unwrap();
    let target = std::env::var("TARGET").unwrap();
    println!("cargo:rerun-if-changed=host/blackbebe_host.c");
    let profile_dir = std::path::Path::new(&out).ancestors().nth(3).unwrap().to_path_buf();
    if target.ends_with("windows-gnu") {
        let object = std::path::Path::new(&out).join("blackbebe_host.o");
        let compiler = cc::Build::new().compiler("clang").get_compiler();
        let status = compiler.to_command()
            .args(["-fms-extensions", "-fno-emulated-tls", "-O2", "-Werror", "-c", "host/blackbebe_host.c", "-o"])
            .arg(&object).status().expect("clang runs");
        assert!(status.success(), "the native TLS launcher did not compile");
        let linker = cc::Build::new().get_compiler();
        let status = linker.to_command().arg(&object)
            .args(["-municode", "-static", "-Wl,--undefined=bb_tls_callback", "-o"])
            .arg(profile_dir.join("blackbebe.exe")).status().expect("the Windows linker runs");
        assert!(status.success(), "blackbebe.exe did not link");
        return;
    }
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
