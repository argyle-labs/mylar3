//! Commands inside Mylar's container, through orca's `container.create`
//! (`action=exec`) called as the caller of the running mylar3 tool.

use plugin_toolkit::prelude::*;

/// Captured result of one command.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(crate = "plugin_toolkit::serde", rename_all = "camelCase")]
pub struct ExecOutput {
    pub exit_code: Option<i64>,
    #[serde(default)]
    pub stdout: String,
    #[serde(default)]
    pub stderr: String,
}

impl ExecOutput {
    pub fn ok(&self) -> bool {
        self.exit_code == Some(0)
    }
}

pub trait ContainerExec {
    fn exec(&self, cmd: &[&str], stdin: Option<&str>) -> Result<ExecOutput>;
}

/// One container, addressed by its id and the id of the system it is on.
pub struct OrcaContainer {
    pub id: String,
    pub system: Option<String>,
}

#[derive(Serialize)]
#[serde(crate = "plugin_toolkit::serde")]
struct CreateArgs<'a> {
    action: &'static str,
    id: &'a str,
    cmd: &'a [&'a str],
    #[serde(skip_serializing_if = "Option::is_none")]
    stdin: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    system: Option<&'a str>,
    execute: bool,
}

impl ContainerExec for OrcaContainer {
    fn exec(&self, cmd: &[&str], stdin: Option<&str>) -> Result<ExecOutput> {
        plugin_toolkit::tool_call::call(
            "container.create",
            &CreateArgs {
                action: "exec",
                id: &self.id,
                cmd,
                stdin,
                system: self.system.as_deref(),
                execute: true,
            },
        )
    }
}
