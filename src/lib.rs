mod acquisition;
mod api;
mod definitions;
pub mod instance;
mod issues;
mod logs;
mod media;
mod reconcile;
mod remediate;
mod sab;
mod secret;
mod series;
mod settings;
mod status;
mod tool;
mod watchlist;

#[cfg(test)]
mod mock;

pub use media::Mylar3Media;

use plugin_toolkit::contract::diagnostics::{
    DiagnoseArgs, DiagnosticsProvider, Finding, FindingKind,
};
use plugin_toolkit::contract::BoxFuture as DiagFuture;

use plugin_toolkit::service::{
    BoxFuture, Routes, Runtime, ServiceBackend, ServiceCapability, ServiceError, ServiceStatus,
    WorkloadSpec,
};

#[derive(Debug, Clone, Copy)]
pub struct Mylar3Backend {
    provider: &'static str,
}

impl Mylar3Backend {
    #[must_use]
    pub const fn new(provider: &'static str) -> Self {
        Self { provider }
    }
}

impl ServiceBackend for Mylar3Backend {
    fn provider(&self) -> &str {
        self.provider
    }

    fn runtimes(&self) -> Vec<Runtime> {
        vec![Runtime::Docker, Runtime::Podman, Runtime::Lxc]
    }

    fn capabilities(&self) -> Vec<ServiceCapability> {
        vec![
            ServiceCapability::Deploy,
            ServiceCapability::Backup,
            ServiceCapability::Restore,
            ServiceCapability::Configure,
            ServiceCapability::Status,
        ]
    }

    fn default_port(&self) -> u16 {
        8090
    }

    fn data_paths(&self) -> Vec<String> {
        vec!["/config".to_owned()]
    }

    fn workload_spec<'a>(
        &'a self,
        _runtime: Runtime,
        _instance: &'a str,
        _routes: &'a Routes,
    ) -> BoxFuture<'a, Result<WorkloadSpec, ServiceError>> {
        Box::pin(async move { Err(ServiceError::unimplemented("mylar3.workload_spec")) })
    }

    fn configure<'a>(
        &'a self,
        instance: &'a str,
        _routes: &'a Routes,
        config: &'a str,
    ) -> BoxFuture<'a, Result<(), ServiceError>> {
        Box::pin(async move {
            let wanted = settings::Settings::parse(config)
                .map_err(|e| ServiceError::Other(format!("{e:#}")))?;
            let torrent = wanted
                .torrent
                .as_ref()
                .map(|t| {
                    settings::download_client(t, |r| {
                        plugin_toolkit::secrets::get_required(r).map(|s| s.expose_secret().clone())
                    })
                })
                .transpose()
                .map_err(|e| ServiceError::Other(format!("{e:#}")))?;
            let m =
                instance::connect(instance).map_err(|e| ServiceError::Other(format!("{e:#}")))?;
            remediate::configure(
                instance,
                &m,
                remediate::ConfigureRequest {
                    usenet_retention: wanted.usenet_retention,
                    torrent: torrent.as_ref(),
                    toggles: &wanted.toggles(),
                    execute: true,
                },
            )
            .await
            .map(drop)
            .map_err(|e| ServiceError::Transport(format!("{e:#}")))
        })
    }

    fn status<'a>(
        &'a self,
        instance: &'a str,
        _routes: &'a Routes,
    ) -> BoxFuture<'a, Result<ServiceStatus, ServiceError>> {
        Box::pin(async move {
            let m =
                instance::connect(instance).map_err(|e| ServiceError::Other(format!("{e:#}")))?;
            let s = status::status(instance, &m, instance::DEFAULT_STUCK_HOURS, false)
                .await
                .map_err(|e| ServiceError::Transport(format!("{e:#}")))?;
            let mut detail = s.findings.join("; ");
            if let Some(e) = &s.config_error {
                if !detail.is_empty() {
                    detail.push_str("; ");
                }
                detail.push_str("settings unknown: ");
                detail.push_str(e);
            }
            if let Some(e) = &s.blocked_providers_error {
                if !detail.is_empty() {
                    detail.push_str("; ");
                }
                detail.push_str("provider blocklist unknown: ");
                detail.push_str(e);
            }
            Ok(ServiceStatus {
                healthy: s.healthy,
                detail,
                ..Default::default()
            })
        })
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Mylar3Diagnostics;

const STUCK_GRAB: &str = "mylar3.stuck_grab";

impl DiagnosticsProvider for Mylar3Diagnostics {
    fn name(&self) -> &str {
        "mylar3"
    }

    fn kinds(&self) -> Vec<FindingKind> {
        vec![STUCK_GRAB.into()]
    }

    fn diagnose(
        &self,
        _args: DiagnoseArgs,
    ) -> DiagFuture<'_, plugin_toolkit::anyhow::Result<Vec<Finding>>> {
        Box::pin(async move {
            let Some((name, m)) = instance::first()? else {
                return Ok(Vec::new());
            };
            let report = reconcile::reconcile(
                &name,
                &m,
                instance::DEFAULT_STUCK_HOURS,
                0,
                reconcile::MAX_LIMIT,
            )
            .await?;
            Ok(report.findings())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declares_provider() {
        let b = Mylar3Backend::new("mylar3");
        assert_eq!(b.provider(), "mylar3");
    }
}
