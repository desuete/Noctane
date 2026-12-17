#[path = "config/supabase_project.rs"]
mod supabase_project;

use std::{env, fs, io, path::Path};

use supabase_project::{read_local_values, resolve_project, KEY_VAR, URL_VAR};

fn main() {
    println!("cargo:rerun-if-changed=config");
    println!("cargo:rerun-if-env-changed={URL_VAR}");
    println!("cargo:rerun-if-env-changed={KEY_VAR}");

    let release = env::var("PROFILE").as_deref() == Ok("release");
    let url = build_value(URL_VAR);
    let key = build_value(KEY_VAR);
    let local = if url.is_none() && key.is_none() && !release {
        let path = Path::new("config/.env.local");
        match fs::read_to_string(path) {
            Ok(text) => Some(text),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => panic!("Could not read src-tauri/config/.env.local: {error}"),
        }
    } else {
        None
    };
    let (url, key) = local
        .as_deref()
        .map(read_local_values)
        .unwrap_or((url.as_deref(), key.as_deref()));

    // Emit both values explicitly so inherited rustc variables cannot bypass validation.
    let project = resolve_project(url, key, release)
        .unwrap_or_else(|error| panic!("Noctane Supabase configuration: {error}"));
    let (url, key) = project.unwrap_or_else(|| {
        println!("cargo:warning=Noctane account sign-in is disabled in this development build. See .env.example.");
        (String::new(), String::new())
    });
    println!("cargo:rustc-env=NOCTANE_BUILD_SUPABASE_URL={url}");
    println!("cargo:rustc-env=NOCTANE_BUILD_SUPABASE_ANON_KEY={key}");

    tauri_build::build();
}

fn build_value(name: &str) -> Option<String> {
    env::var_os(name).map(|value| {
        value
            .into_string()
            .unwrap_or_else(|_| panic!("Noctane Supabase configuration: {name} must be UTF-8."))
    })
}
