use std::{
    env, fs,
    path::{Path, PathBuf},
};
use xdgen::{App, Context, FluentString};

fn emit_rerun_recursive(path: &Path) {
    println!("cargo:rerun-if-changed={}", path.display());
    if let Ok(entries) = fs::read_dir(path) {
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for entry in paths {
            if entry.is_dir() {
                emit_rerun_recursive(&entry);
            } else {
                println!("cargo:rerun-if-changed={}", entry.display());
            }
        }
    }
}

fn resolve_target_dir() -> PathBuf {
    if let Some(target_dir) = env::var_os("CARGO_TARGET_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(target_dir);
    }
    if let Some(out_dir) = env::var_os("OUT_DIR") {
        for ancestor in Path::new(&out_dir).ancestors() {
            if ancestor.join("CACHEDIR.TAG").is_file() {
                return ancestor.to_path_buf();
            }
        }
    }
    PathBuf::from("target")
}

fn main() {
    emit_rerun_recursive(Path::new("i18n"));
    emit_rerun_recursive(Path::new("resources"));

    let ctx = Context::new("i18n", env::var("CARGO_PKG_NAME").unwrap()).unwrap();
    let app = App::new(FluentString("app-title"))
        .comment(FluentString("app-comment"))
        .keywords(FluentString("app-keywords"));

    let desktop_entry = app.expand_desktop("resources/app.desktop", &ctx).unwrap();
    let metainfo = app
        .expand_metainfo("resources/app.metainfo.xml", &ctx)
        .unwrap();

    let output = resolve_target_dir().join("xdgen");
    fs::create_dir_all(&output).unwrap();
    fs::write(output.join("app.desktop"), desktop_entry).unwrap();
    fs::write(output.join("app.metainfo.xml"), metainfo).unwrap();
}
