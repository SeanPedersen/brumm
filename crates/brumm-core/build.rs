//! Compiles deployment URLs into the core, so every build of this checkout, `cargo run`
//! included, uses the deployed services. Each comes from its variable in the environment, else
//! from its key in the gitignored `deploy/.env`; without either, the build goes without it:
//!
//! - `BRUMM_PUSH_URL` / `PUSH_URL`: the push gateway (`push::Gateway::configured`, deploy/PUSH.md).
//! - `BRUMM_WEB_URL` / `PUBLIC_URL`: the web client, for https invite links (`invite`).

use std::path::Path;

const DEPLOY_ENV: &str = "../../deploy/.env";
/// (compile-time variable, key in `deploy/.env`)
const URLS: [(&str, &str); 2] = [
    ("BRUMM_PUSH_URL", "PUSH_URL="),
    ("BRUMM_WEB_URL", "PUBLIC_URL="),
];

fn main() {
    let env_file = Path::new(env!("CARGO_MANIFEST_DIR")).join(DEPLOY_ENV);
    println!("cargo:rerun-if-changed={}", env_file.display());
    let text = std::fs::read_to_string(&env_file).unwrap_or_default();
    for (var, key) in URLS {
        println!("cargo:rerun-if-env-changed={var}");
        if std::env::var_os(var).is_some() {
            continue;
        }
        if let Some(url) = text
            .lines()
            .find_map(|line| line.trim().strip_prefix(key))
            .map(str::trim)
            .filter(|url| !url.is_empty())
        {
            println!("cargo:rustc-env={var}={url}");
        }
    }
}
