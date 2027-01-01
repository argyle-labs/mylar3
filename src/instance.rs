use plugin_toolkit::anyhow::{anyhow, Result};
use plugin_toolkit::contract::config::OrcaEnv;
use plugin_toolkit::instances::{instances, InstanceConfig, PluginInstance};
use plugin_toolkit::secrets::get_required;
use plugin_toolkit::tool_manifest::minimal_ctx;
use serde::Deserialize;

use crate::api::Mylar;

pub(crate) const DEFAULT_STUCK_HOURS: u32 = 24;

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
pub struct Mylar3Instance {
    pub base_url: String,
    #[serde(default)]
    pub web_username: Option<String>,
}

impl InstanceConfig for Mylar3Instance {
    const PLUGIN: &'static str = "mylar3";
}

fn enabled() -> Result<Vec<PluginInstance<Mylar3Instance>>> {
    let mut ctx = minimal_ctx(OrcaEnv::default());
    ctx.set_plugin_principal(Mylar3Instance::PLUGIN);
    let mut all: Vec<_> = instances::<Mylar3Instance>(&ctx)?
        .into_iter()
        .filter(|i| i.enabled)
        .collect();
    all.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(all)
}

fn secret(instance: &PluginInstance<Mylar3Instance>, key: &str) -> Result<String> {
    let decl = instance
        .secrets
        .get(key)
        .ok_or_else(|| anyhow!("instance `{}` has no `{key}` secret", instance.name))?;
    Ok(get_required(&decl.path.to_string())?
        .expose_secret()
        .clone())
}

fn connect_to(instance: &PluginInstance<Mylar3Instance>) -> Result<Mylar> {
    let web_auth = match instance
        .config
        .web_username
        .as_deref()
        .filter(|u| !u.is_empty())
    {
        Some(user) => Some((user.to_owned(), secret(instance, "web_password")?)),
        None => None,
    };
    Ok(Mylar::new(
        &instance.config.base_url,
        &secret(instance, "api_key")?,
        web_auth,
    ))
}

pub(crate) fn connect(name: &str) -> Result<Mylar> {
    let all = enabled()?;
    let instance = all
        .iter()
        .find(|i| i.name == name)
        .ok_or_else(|| anyhow!("no enabled mylar3 instance `{name}`"))?;
    connect_to(instance)
}

pub(crate) fn first() -> Result<Option<(String, Mylar)>> {
    enabled()?
        .first()
        .map(|i| Ok((i.name.clone(), connect_to(i)?)))
        .transpose()
}
