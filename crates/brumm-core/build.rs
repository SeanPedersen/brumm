//! Compiles the push gateway URL into the core (read by `push::Gateway::configured`), so every
//! build of this checkout, `cargo run` included, reaches the deployed gateway. Source:
//! `BRUMM_PUSH_URL` from the environment, else `PUSH_URL` in the gitignored `deploy/.env`
//! (see deploy/PUSH.md). Without either, builds simply have no gateway.

use std::path::Path;

const URL_VAR: &str = "BRUMM_PUSH_URL";
const DEPLOY_ENV: &str = "../../deploy/.env";
const DEPLOY_KEY: &str = "PUSH_URL=";

fn main() {
    println!("cargo:rerun-if-env-changed={URL_VAR}");
    let env_file = Path::new(env!("CARGO_MANIFEST_DIR")).join(DEPLOY_ENV);
    println!("cargo:rerun-if-changed={}", env_file.display());
    if std::env::var_os(URL_VAR).is_some() {
        return;
    }
    let Ok(text) = std::fs::read_to_string(&env_file) else {
        return;
    };
    if let Some(url) = text
        .lines()
        .find_map(|line| line.trim().strip_prefix(DEPLOY_KEY))
        .map(str::trim)
        .filter(|url| !url.is_empty())
    {
        println!("cargo:rustc-env={URL_VAR}={url}");
    }
}
