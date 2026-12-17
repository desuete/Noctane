use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde_json::Value;
use url::Url;

pub const URL_VAR: &str = "NOCTANE_SUPABASE_URL";
pub const KEY_VAR: &str = "NOCTANE_SUPABASE_ANON_KEY";

pub fn jwt_claims(token: &str) -> Option<Value> {
    let (header, rest) = token.split_once('.')?;
    let (claims, signature) = rest.split_once('.')?;
    if [header, claims, signature].iter().any(|part| {
        part.is_empty()
            || !part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    }) {
        return None;
    }
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(claims).ok()?).ok()
}

pub fn resolve_project(
    url: Option<&str>,
    key: Option<&str>,
    release: bool,
) -> Result<Option<(String, String)>, &'static str> {
    let (value, key) = match (url.map(str::trim), key.map(str::trim)) {
        (None, None) if !release => return Ok(None),
        (Some(url), Some(key)) if !url.is_empty() && !key.is_empty() => (url, key),
        _ => return Err("Supply both NOCTANE_SUPABASE_URL and NOCTANE_SUPABASE_ANON_KEY."),
    };

    let url =
        Url::parse(value).map_err(|_| "NOCTANE_SUPABASE_URL must be a Supabase project origin.")?;
    let loopback = matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"));
    if !(url.scheme() == "https" || (!release && url.scheme() == "http" && loopback))
        || value
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("NOCTANE_SUPABASE_URL must be an HTTPS project origin. Loopback HTTP is supported in development.");
    }

    let publishable = key.strip_prefix("sb_publishable_").is_some_and(|value| {
        value.len() >= 8
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    });
    let anon = jwt_claims(key)
        .and_then(|claims| claims.get("role").cloned())
        .is_some_and(|role| role == "anon");
    if key.len() > 4096 || !(publishable || anon) {
        return Err("NOCTANE_SUPABASE_ANON_KEY must be a publishable key or a legacy anon JWT.");
    }
    Ok(Some((
        url.as_str().trim_end_matches('/').to_owned(),
        key.to_owned(),
    )))
}

pub fn read_local_values(text: &str) -> (Option<&str>, Option<&str>) {
    let (mut url, mut key) = (None, None);
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        let Some((name, value)) = line.strip_prefix("export ").unwrap_or(line).split_once('=')
        else {
            continue;
        };
        let value = value.trim().trim_matches(['\'', '"']);
        match name.trim() {
            URL_VAR => url = Some(value),
            KEY_VAR => key = Some(value),
            _ => {}
        }
    }
    (url, key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_requires_a_pair_and_rejects_privileged_keys() {
        assert!(resolve_project(None, None, true)
            .unwrap_err()
            .contains(URL_VAR));
        assert!(resolve_project(Some("https://project.example"), None, false).is_err());
        assert!(resolve_project(None, None, false).unwrap().is_none());
        let origin = Some("https://project.example/");
        let service_role = format!(
            "e30.{}.signature",
            URL_SAFE_NO_PAD.encode(br#"{"role":"service_role"}"#)
        );
        for key in ["sb_secret_privatevalue", "password123", &service_role] {
            assert!(resolve_project(origin, Some(key), true)
                .unwrap_err()
                .contains(KEY_VAR));
        }
        let anon = format!(
            "e30.{}.signature",
            URL_SAFE_NO_PAD.encode(br#"{"role":"anon"}"#)
        );
        assert!(resolve_project(origin, Some(&anon), true)
            .unwrap()
            .is_some());
        assert!(resolve_project(Some("http://localhost:54321"), Some(&anon), true).is_err());
        assert!(
            resolve_project(Some("https://user:pass@project.example"), Some(&anon), true).is_err()
        );
    }

    #[test]
    fn reads_development_file_and_normalizes_the_project_origin() {
        let (url, key) = read_local_values(
            "# ignored\nexport NOCTANE_SUPABASE_URL='http://localhost:54321/'\nNOCTANE_SUPABASE_ANON_KEY=sb_publishable_only_a_fixture\nOTHER=ignored\n",
        );
        assert_eq!(
            resolve_project(url, key, false).unwrap().unwrap(),
            (
                "http://localhost:54321".into(),
                "sb_publishable_only_a_fixture".into()
            )
        );
    }
}
