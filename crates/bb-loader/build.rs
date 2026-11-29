const HOSTS: usize = 4;

fn main() {
    let out = std::env::var("OUT_DIR").unwrap();
    let target = std::env::var("TARGET").unwrap();
    println!("cargo:rerun-if-changed=tls_host/tls_host.c");
    if target.ends_with("windows-gnu") {
        let object = std::path::Path::new(&out).join("tls_host.o");
        let compiler = cc::Build::new().compiler("clang").get_compiler();
        let status = compiler.to_command()
            .args(["-fms-extensions", "-fno-emulated-tls", "-O2", "-Werror", "-c", "tls_host/tls_host.c", "-o"])
            .arg(&object).status().expect("clang runs");
        assert!(status.success(), "the native TLS host did not compile");
        let linker = cc::Build::new().get_compiler();
        let status = linker.to_command().arg(&object).args(["-shared", "-static", "-o"])
            .arg(format!("{out}/bb_tls_host.dll")).status().expect("the Windows linker runs");
        assert!(status.success(), "the TLS host did not link");
    } else {
        let mut cl = cc::windows_registry::find(&target, "cl.exe").expect("the MSVC compiler (cl.exe) for the TLS host");
        let status = cl
            .args(["/nologo", "/LD", "/O2", "/MD", "/W4", "/WX", "tls_host/tls_host.c"])
            .arg(format!("/Fe:{out}/bb_tls_host.dll"))
            .arg(format!("/Fo:{out}\\"))
            .status()
            .expect("cl.exe runs");
        assert!(status.success(), "the TLS host did not build");
    }
    for i in 0..HOSTS {
        std::fs::copy(format!("{out}/bb_tls_host.dll"), format!("{out}/bb_tls_host_{i}.dll")).expect("a TLS host copy");
    }
}
