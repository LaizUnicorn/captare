//! Embeds the UI icons and translations so the binary is self-contained.

use std::fmt::Write;
use std::path::Path;

fn main() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/icons/ui");
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .expect("assets/icons/ui")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".svg"))
        .collect();
    names.sort();
    let mut out = String::from("pub static ICONS: &[(&str, &[u8])] = &[\n");
    for n in &names {
        let path = dir.join(n).canonicalize().unwrap();
        writeln!(
            out,
            "    (\"icons/{n}\", include_bytes!({:?})),",
            path.display().to_string()
        )
        .unwrap();
    }
    out.push_str("];\n");
    let dest = Path::new(&std::env::var("OUT_DIR").unwrap()).join("icons.rs");
    std::fs::write(dest, out).unwrap();

    // UI translations: `assets/i18n/<code>.toml`, plus the English template (used by
    // the pseudo-language and the tests).
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/i18n");
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .expect("assets/i18n")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".toml") && n != "template.toml")
        .collect();
    names.sort();
    let mut out = String::from("pub static CATALOGS: &[(&str, &str)] = &[\n");
    for n in &names {
        let path = dir.join(n).canonicalize().unwrap();
        println!("cargo:rerun-if-changed={}", path.display());
        writeln!(out, "    ({:?}, include_str!({:?})),", n.trim_end_matches(".toml"), path.display().to_string()).unwrap();
    }
    out.push_str("];\n");
    let template = dir.join("template.toml").canonicalize().expect("assets/i18n/template.toml");
    println!("cargo:rerun-if-changed={}", template.display());
    writeln!(out, "pub static TEMPLATE: &str = include_str!({:?});", template.display().to_string()).unwrap();
    std::fs::write(Path::new(&std::env::var("OUT_DIR").unwrap()).join("i18n.rs"), out).unwrap();

    // Windows: the app icon (title bars, taskbar, Explorer, Start menu) and the manifest
    // (per-monitor DPI awareness, Common Controls 6).
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let rc = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/windows/captare.rc");
        for f in ["captare.rc", "captare.exe.manifest"] {
            println!("cargo:rerun-if-changed={}", rc.with_file_name(f).display());
        }
        println!("cargo:rerun-if-changed={}", Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/icons/captare.ico").display());
        let v = env!("CARGO_PKG_VERSION");
        let n: Vec<u32> = v.split(['.', '-']).take(3).map(|p| p.parse().unwrap_or(0)).collect();
        let macros = [format!("VER_NUM={},{},{},0", n[0], n[1], n[2]), format!("VER_STR=\"{v}\"")];
        embed_resource::compile_for(&rc, ["captare"], &macros).manifest_required().unwrap();
    }
}
