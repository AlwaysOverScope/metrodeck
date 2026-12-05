use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=METRODECK_PAYLOAD_GZ");
    println!("cargo:rerun-if-env-changed=METRODECK_DAEMON_PAYLOAD_GZ");
    println!("cargo:rerun-if-env-changed=METRODECK_VERSION");
    println!("cargo:rerun-if-changed=../src-tauri/icons/icon.ico");
    println!("cargo:rerun-if-changed=src/installer.html");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR missing"));
    let payload_path = match env::var("METRODECK_PAYLOAD_GZ") {
        Ok(p) if !p.trim().is_empty() && PathBuf::from(&p).is_file() => {
            println!("cargo:rerun-if-changed={p}");
            PathBuf::from(p)
        }
        _ => {
            // Allow `cargo check` / dev builds without a pre-built payload archive.
            let dummy = out_dir.join("empty-payload.gz");
            if !dummy.exists() {
                let _ = fs::write(&dummy, b"");
            }
            dummy
        }
    };
    println!(
        "cargo:rustc-env=METRODECK_EMBED_PAYLOAD={}",
        payload_path.display()
    );

    // Optional second payload: the MetroDeck Core daemon, installed next to MetroDeck.exe.
    let daemon_payload_path = match env::var("METRODECK_DAEMON_PAYLOAD_GZ") {
        Ok(p) if !p.trim().is_empty() && PathBuf::from(&p).is_file() => {
            println!("cargo:rerun-if-changed={p}");
            PathBuf::from(p)
        }
        _ => {
            let dummy = out_dir.join("empty-daemon-payload.gz");
            if !dummy.exists() {
                let _ = fs::write(&dummy, b"");
            }
            dummy
        }
    };
    println!(
        "cargo:rustc-env=METRODECK_EMBED_DAEMON_PAYLOAD={}",
        daemon_payload_path.display()
    );

    let app_version = env::var("METRODECK_VERSION")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.1.0".into()));
    println!("cargo:rustc-env=METRODECK_APP_VERSION={app_version}");

    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon_with_id("../src-tauri/icons/icon.ico", "1");
        res.set("ProductName", "MetroDeck Setup");
        res.set("FileDescription", "MetroDeck Installer");
        res.set("CompanyName", "AlwaysOverScope");
        res.set("LegalCopyright", "AlwaysOverScope");
        res.set("ProductVersion", &app_version);
        res.set("FileVersion", &app_version);
        if let Err(e) = res.compile() {
            panic!("failed to compile Windows resource icon: {e}");
        }
    }
}
