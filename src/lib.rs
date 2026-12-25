mod acquisition;
mod api;
mod definitions;
mod issues;
mod logs;
mod media;
mod reconcile;
mod remediate;
mod sab;
mod secret;
mod series;
mod status;
pub mod tools;
mod watchlist;

#[cfg(test)]
mod mock;

pub use media::Mylar3Media;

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
        _instance: &'a str,
        _routes: &'a Routes,
        _config: &'a str,
    ) -> BoxFuture<'a, Result<(), ServiceError>> {
        Box::pin(async move {
            Err(ServiceError::Other(
                "mylar3 settings are planned by `mylar3.configure` (admin, dry run by default)"
                    .into(),
            ))
        })
    }

    fn status<'a>(
        &'a self,
        instance: &'a str,
        _routes: &'a Routes,
    ) -> BoxFuture<'a, Result<ServiceStatus, ServiceError>> {
        Box::pin(async move {
            let m = tools::connect(instance)
                .await
                .map_err(|e| ServiceError::Other(format!("{e:#}")))?;
            let s = status::status(instance, &m, tools::DEFAULT_STUCK_HOURS, false)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declares_provider() {
        let b = Mylar3Backend::new("mylar3");
        assert_eq!(b.provider(), "mylar3");
    }
}
