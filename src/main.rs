mod config;
use anyhow::{Context, Result, anyhow, bail, ensure};
use clap::Parser;
use config::Profile;
use reqwest::blocking::Client;
use serde_json::{Value, json};
use std::{collections::BTreeMap, io::Read, time::Duration};

#[derive(Parser)]
#[command(disable_help_flag = true)]
struct Options {
    kind: String,
    action: String,
    id: Option<String>,
    #[arg(long, default_value = "")]
    config: String,
    #[arg(long, default_value = "")]
    profile: String,
    #[arg(long, default_value = "")]
    endpoint: String,
    #[arg(long, default_value = "")]
    owner: String,
    #[arg(long, default_value = "")]
    file: String,
    #[arg(long, default_value = "")]
    user: String,
    #[arg(long, default_value = "")]
    role: String,
    #[arg(long, default_value = "")]
    columns: String,
    #[arg(long, default_value = "")]
    field: String,
    #[arg(long, default_value = "")]
    value: String,
    #[arg(long, default_value = "")]
    sort_field: String,
    #[arg(long, default_value = "")]
    sort_order: String,
    #[arg(long, default_value = "")]
    organization: String,
    #[arg(long, default_value_t = 0)]
    page: u64,
    #[arg(long, default_value_t = 0)]
    page_size: u64,
    #[arg(long,default_value="30s",value_parser=humantime::parse_duration)]
    timeout: Duration,
    #[arg(long,num_args=0..=1,require_equals=true,default_missing_value="true")]
    dry_run: bool,
    #[arg(long,num_args=0..=1,require_equals=true,default_missing_value="true")]
    show_secrets: bool,
}

fn read_json(reader: impl Read, limit: u64) -> Result<Value> {
    let mut buf = Vec::new();
    reader.take((limit << 20) + 1).read_to_end(&mut buf)?;
    ensure!(buf.len() as u64 <= limit << 20, "JSON exceeds {limit} MiB");
    Ok(serde_json::from_slice(&buf)?)
}

fn input(file: &str) -> Result<Value> {
    ensure!(!file.is_empty(), "--file is required");
    let v = if file == "-" {
        read_json(std::io::stdin(), 32)?
    } else {
        read_json(std::fs::File::open(file)?, 32)?
    };
    ensure!(v.is_object(), "input must be a JSON object");
    Ok(v)
}

fn main() -> std::process::ExitCode {
    if let Err(e) = run() {
        let mut msg = format!("{e:#}");
        for k in ["CASDOOR_TOKEN", "CASDOOR_CLIENT_SECRET"] {
            if let Ok(s) = std::env::var(k)
                && !s.is_empty()
            {
                msg = msg.replace(&s, "[REDACTED]")
            }
        }
        eprintln!("{}", json!({"error":{"message":msg}}));
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}

fn run() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.is_empty()
        || args[0] == "help"
        || args.iter().any(|s| matches!(s.as_str(), "-h" | "--help"))
    {
        print!("{}", include_str!("usage.txt"));
        return Ok(());
    }
    if matches!(args[0].as_str(), "version" | "--version") {
        println!(
            "{}",
            json!({"version":option_env!("CASDOOR_VERSION").unwrap_or("dev")})
        );
        return Ok(());
    }
    // Accept the original Go flag parser's single-dash long options.
    let args = std::env::args().map(|s| {
        if s.starts_with('-') && s.len() > 2 && s.as_bytes()[1].is_ascii_alphabetic() {
            format!("-{s}")
        } else {
            s
        }
    });
    let o = Options::try_parse_from(args)?;
    ensure!(!o.timeout.is_zero(), "timeout must be positive");
    let p = Profile::load(&o)?;
    let mut result = execute(&o, &p).map_err(|e| {
        let mut msg = format!("{e:#}");
        for secret in [&p.client_secret, &p.access_token] {
            if !secret.is_empty() {
                msg = msg.replace(secret, "[REDACTED]")
            }
        }
        anyhow!(msg)
    })?;
    if !o.show_secrets {
        redact(&mut result)
    }
    println!("{result:#}");
    Ok(())
}

fn redact(v: &mut Value) {
    match v {
        Value::Array(a) => a.iter_mut().for_each(redact),
        Value::Object(m) => {
            for (k, v) in m {
                let k = k.to_ascii_lowercase().replace(['_', '-'], "");
                if (!v.is_null() && v != "")
                    && (k.contains("secret")
                        || k.contains("password")
                        || k.contains("token")
                        || matches!(k.as_str(), "accesskey" | "privatekey" | "hash" | "prehash"))
                {
                    *v = json!("[REDACTED]")
                } else {
                    redact(v)
                }
            }
        }
        _ => {}
    }
}

type Query = BTreeMap<&'static str, String>;
struct Api<'a> {
    p: &'a Profile,
    client: Client,
    dry: bool,
}
impl Api<'_> {
    fn request(&self, action: &str, q: &Query, body: Option<Value>) -> Result<Value> {
        let path = format!("/api/{action}");
        let url = format!("{}{path}", self.p.endpoint);
        let req = if let Some(body) = body {
            if self.dry {
                let query = if action.starts_with("delete-") {
                    Value::Null
                } else {
                    Value::Object(q.iter().map(|(k, v)| (k.to_string(), json!([v]))).collect())
                };
                return Ok(
                    json!({"dryRun":true,"data":{"method":"POST","path":path,"query":query,"body":body}}),
                );
            }
            self.client.post(url).json(&body)
        } else {
            self.client.get(url)
        };
        let req = if self.p.access_token.is_empty() {
            req.basic_auth(&self.p.client_id, Some(&self.p.client_secret))
        } else {
            req.bearer_auth(&self.p.access_token)
        };
        let response = req
            .query(q)
            .header("Accept", "application/json")
            .send()
            .context("request failed")?;
        ensure!(
            response.status().is_success(),
            "HTTP {} from {action}",
            response.status().as_u16()
        );
        let mut v = read_json(response, 32)?;
        let Some(status) = v["status"].as_str() else {
            return Ok(json!({"data":v}));
        };
        ensure!(
            status == "ok",
            "API {status}: {}",
            v["msg"].as_str().unwrap_or_default()
        );
        let mut result = json!({"data":v["data"].take()});
        if !v["data2"].is_null() {
            result["total"] = v["data2"].take()
        }
        if let Some(s @ ("Affected" | "Unaffected")) = result["data"].as_str() {
            result["affected"] = json!(s == "Affected")
        }
        Ok(result)
    }
}

fn split_id(id: &str) -> Result<(&str, &str)> {
    let (a, b) = id.split_once('/').context("ID must be OWNER/NAME")?;
    ensure!(
        !a.trim().is_empty() && !b.trim().is_empty() && !b.contains('/'),
        "ID must be OWNER/NAME"
    );
    Ok((a, b))
}
fn identity(v: &Value) -> Result<String> {
    let id = format!(
        "{}/{}",
        v["owner"].as_str().context("expected owner")?,
        v["name"].as_str().context("expected name")?
    );
    split_id(&id)?;
    Ok(id)
}

fn validate_members(v: &Value) -> Result<()> {
    for key in ["users", "roles"] {
        if v[key].is_null() {
            continue;
        }
        for m in v[key]
            .as_array()
            .with_context(|| format!("{key} must be an array"))?
        {
            split_id(m.as_str().context("expected member ID")?)?;
        }
    }
    Ok(())
}

fn list_query(o: &Options, p: &Profile) -> Result<Query> {
    ensure!(o.id.is_none(), "list takes no positional arguments");
    ensure!(
        !p.owner.is_empty(),
        "list requires --owner (or profile owner / CASDOOR_OWNER)"
    );
    ensure!(
        (o.page == 0) == (o.page_size == 0),
        "--page and --page-size must both be positive"
    );
    ensure!(
        o.field.is_empty() == o.value.is_empty(),
        "--field and --value must be provided together"
    );
    ensure!(
        matches!(o.sort_order.as_str(), "" | "ascend" | "descend"),
        "sort order must be ascend or descend"
    );
    let mut q = Query::from([("owner", p.owner.clone())]);
    if o.page > 0 {
        q.insert("p", o.page.to_string());
        q.insert("pageSize", o.page_size.to_string());
    }
    for (k, v) in [
        ("field", &o.field),
        ("value", &o.value),
        ("sortField", &o.sort_field),
        ("sortOrder", &o.sort_order),
    ] {
        if !v.is_empty() {
            ensure!(
                o.page > 0,
                "filters and sorting require --page and --page-size on the legacy server"
            );
            q.insert(k, v.clone());
        }
    }
    if !o.organization.is_empty() {
        ensure!(
            o.kind == "application" && o.page == 0,
            "--organization requires unpaginated application list"
        );
        q.insert("organization", o.organization.clone());
    }
    Ok(q)
}

fn execute(o: &Options, p: &Profile) -> Result<Value> {
    let (kind, action) = (o.kind.as_str(), o.action.as_str());
    if kind == "config" {
        ensure!(action == "show" && o.id.is_none(), "expected config show");
        return Ok(
            json!({"data":{"endpoint":p.endpoint,"owner":p.owner,"clientId":p.client_id,"basicAuthConfigured":!p.client_secret.is_empty(),"bearerAuthConfigured":!p.access_token.is_empty()}}),
        );
    }
    let membership = matches!(kind, "role" | "permission");
    ensure!(
        membership || matches!(kind, "user" | "application"),
        "unknown resource {kind:?}"
    );
    let api = Api {
        p,
        client: Client::builder()
            .user_agent("casdoor-cli")
            .timeout(o.timeout)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()?,
        dry: o.dry_run,
    };
    if action == "list" {
        return api.request(&format!("get-{kind}s"), &list_query(o, p)?, None);
    }
    if action == "create" {
        ensure!(
            o.id.is_none(),
            "create takes no positional arguments; identity comes from --file"
        );
        let mut obj = input(&o.file)?;
        identity(&obj)?;
        if obj.get("createdTime").is_none() {
            obj["createdTime"] =
                json!(chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        }
        if membership {
            validate_members(&obj)?
        }
        return api.request(&format!("add-{kind}"), &Query::new(), Some(obj));
    }
    let id =
        o.id.as_deref()
            .context("expected exactly one OWNER/NAME ID")?;
    let (owner, name) = split_id(id)?;
    let mut q = Query::from([("id", id.to_string())]);
    let get = format!("get-{kind}");
    match action {
        "get" => {
            let r = api.request(&get, &q, None)?;
            ensure!(!r["data"].is_null(), "{kind} {id} not found");
            Ok(r)
        }
        "delete" => api.request(
            &format!("delete-{kind}"),
            &Query::new(),
            Some(json!({"owner":owner,"name":name})),
        ),
        "by-role" if kind == "permission" => api.request("get-permissions-by-role", &q, None),
        "update" | "add-user" | "remove-user" | "add-role" | "remove-role" => {
            let patch = if action == "update" {
                let v = input(&o.file)?;
                let m = v.as_object().context("invalid patch")?;
                ensure!(!m.is_empty(), "empty update");
                if kind == "user" {
                    ensure!(
                        !m.keys()
                            .chain([&o.columns])
                            .any(|k| k.to_ascii_lowercase().contains("password")),
                        "user passwords require the dedicated server password API, not update"
                    )
                }
                Some(v)
            } else {
                ensure!(membership, "membership commands require role or permission");
                None
            };
            let mut obj = api.request(&get, &q, None)?["data"].take();
            ensure!(
                identity(&obj)? == id,
                "server returned a different or invalid identity"
            );
            if let Some(Value::Object(patch)) = patch {
                obj.as_object_mut().context("invalid object")?.extend(patch);
                ensure!(
                    identity(&obj)? == id,
                    "owner/name changes are not supported; use the server's rename workflow"
                )
            } else {
                let (field, member) = if action.ends_with("role") {
                    ("roles", &o.role)
                } else {
                    ("users", &o.user)
                };
                split_id(member).context("membership requires a valid --user or --role")?;
                if obj[field].is_null() {
                    obj[field] = json!([])
                }
                let values = obj[field]
                    .as_array_mut()
                    .context("invalid membership array from server")?;
                if action.starts_with("remove-") {
                    values.retain(|v| v != member)
                } else if !values.contains(&json!(member)) {
                    values.push(json!(member))
                }
            }
            if membership {
                validate_members(&obj)?
            }
            if !o.columns.is_empty() {
                ensure!(
                    kind == "user",
                    "--columns is only supported for user update"
                );
                q.insert("columns", o.columns.clone());
            }
            api.request(&format!("update-{kind}"), &q, Some(obj))
        }
        _ => bail!("unknown action {action:?}"),
    }
}
