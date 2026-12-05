use std::{env, fs, path::PathBuf, process::Command};

fn main() {
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    embed_version(&manifest);
    if env::var_os("CARGO_FEATURE_EMBED_UI").is_none() {
        return;
    }
    let dist = manifest.join("../frontend/dist");
    println!("cargo:rerun-if-changed={}", dist.display());
    let folder = if dist.join("index.html").is_file() {
        dist.canonicalize().expect("resolve frontend/dist")
    } else {
        let folder = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("ui-placeholder");
        fs::create_dir_all(&folder).expect("create UI placeholder directory");
        fs::write(
            folder.join("index.html"),
            "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><title>BESS Dashboard</title><h1>BESS Dashboard</h1><p>UI not bundled; build the frontend first.</p></html>",
        )
        .expect("write UI placeholder");
        folder
    };
    println!("cargo:rustc-env=BESS_EMBED_DIR={}", folder.display());
}

fn embed_version(manifest: &std::path::Path) {
    fn git(dir: &std::path::Path, args: &[&str]) -> Option<String> {
        let output = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .ok()?;
        output.status.success().then_some(())?;
        Some(String::from_utf8(output.stdout).ok()?.trim().to_owned())
    }

    println!("cargo:rerun-if-env-changed=BESS_GIT_SHA");
    let git_dir = manifest.join("../.git");
    if git_dir.exists() {
        for name in ["HEAD", "packed-refs"] {
            if let Some(path) = git(manifest, &["rev-parse", "--git-path", name]) {
                let path = manifest.join(path);
                if path.exists() {
                    println!("cargo:rerun-if-changed={}", path.display());
                }
            }
        }
        if let Some(reference) = git(manifest, &["symbolic-ref", "-q", "HEAD"]) {
            if let Some(path) = git(manifest, &["rev-parse", "--git-path", &reference]) {
                println!("cargo:rerun-if-changed={}", manifest.join(path).display());
            }
        }
    }
    let mut version = env::var("CARGO_PKG_VERSION").expect("package version");
    let sha = env::var("BESS_GIT_SHA")
        .ok()
        .filter(|sha| !sha.is_empty())
        .or_else(|| {
            git_dir
                .exists()
                .then(|| git(manifest, &["rev-parse", "HEAD"]))
                .flatten()
        });
    if let Some(sha) =
        sha.filter(|sha| sha.len() >= 7 && sha.bytes().all(|c| c.is_ascii_hexdigit()))
    {
        version.push_str(&format!(" ({})", &sha[..12.min(sha.len())]));
    }
    println!("cargo:rustc-env=BESS_BUILD_VERSION={version}");
}
