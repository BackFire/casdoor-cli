use anyhow::{Context, Result, ensure};
use reqwest::Url;
use serde::Deserialize;
use std::{collections::HashMap, env, fs, path::PathBuf};

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Config {
    default_profile: String,
    profiles: HashMap<String, Profile>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Profile {
    pub endpoint: String,
    pub owner: String,
    pub client_id: String,
    pub client_secret: String,
    pub access_token: String,
}

fn setting(flag: &str, key: &str, default: String) -> String {
    if !flag.is_empty() {
        return flag.into();
    }
    env::var(key)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or(default)
}

impl Profile {
    pub fn load(o: &crate::Options) -> Result<Self> {
        let file = setting(&o.config, "CASDOOR_CONFIG", String::new());
        let path = if file.is_empty() {
            let base = match env::var("XDG_CONFIG_HOME") {
                Ok(b) if !b.is_empty() => PathBuf::from(b),
                _ => PathBuf::from(env::var("HOME")?).join(".config"),
            };
            base.join("casdoor/config.json")
        } else {
            PathBuf::from(&file)
        };
        let mut cfg: Config = if !file.is_empty() || path.try_exists()? {
            let f = fs::File::open(path).context("read config")?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                ensure!(
                    f.metadata()?.permissions().mode() & 0o077 == 0,
                    "config must have permissions 0600"
                );
            }
            serde_json::from_reader(f).map_err(|_| anyhow::anyhow!("invalid config JSON"))?
        } else {
            Config::default()
        };
        let name = setting(&o.profile, "CASDOOR_PROFILE", cfg.default_profile);
        let mut p = if name.is_empty() {
            Profile::default()
        } else {
            cfg.profiles
                .remove(&name)
                .with_context(|| format!("profile {name:?} not found"))?
        };
        p.endpoint = setting(&o.endpoint, "CASDOOR_ENDPOINT", p.endpoint)
            .trim_end_matches('/')
            .into();
        let u = Url::parse(&p.endpoint).context("invalid endpoint")?;
        ensure!(
            matches!(u.scheme(), "http" | "https")
                && u.has_host()
                && u.username().is_empty()
                && u.password().is_none()
                && u.query().is_none()
                && u.fragment().is_none(),
            "endpoint must be an HTTP(S) URL without userinfo, query, or fragment"
        );

        ensure!(
            u.scheme() == "https"
                || matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")),
            "HTTP allowed on loopback only"
        );
        p.owner = setting(&o.owner, "CASDOOR_OWNER", p.owner);
        p.client_id = setting("", "CASDOOR_CLIENT_ID", p.client_id);
        p.client_secret = setting("", "CASDOOR_CLIENT_SECRET", p.client_secret);
        p.access_token = setting("", "CASDOOR_TOKEN", p.access_token);
        ensure!(
            !p.access_token.is_empty() || (!p.client_id.is_empty() && !p.client_secret.is_empty()),
            "set clientId/clientSecret or accessToken in a profile or CASDOOR_* environment variables"
        );
        Ok(p)
    }
}
