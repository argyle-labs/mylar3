use plugin_toolkit::prelude::*;

use crate::instance;
use crate::logs::{self, LogsReport};

#[orca::object(args)]
pub struct Mylar3LogsArgs {
    #[arg(long)]
    pub(crate) name: String,
    #[arg(long)]
    #[orca(default)]
    pub(crate) grep: Option<String>,
    #[arg(long, default_value_t = logs::DEFAULT_LINES)]
    #[orca(default = logs::DEFAULT_LINES)]
    pub(crate) lines: usize,
    #[arg(long, default_value_t = 0)]
    #[orca(default)]
    pub(crate) offset: usize,
}

#[orca::tool(
    id = "01a267e5-fd35-7b1c-b8c7-c8b67b847d79",
    domain = "mylar3",
    verb = "logs",
    role = "read",
    description = "Tail Mylar's web log table, since the API's getLogs is always empty on v0.11."
)]
async fn mylar3_logs(args: Mylar3LogsArgs, _ctx: &ToolCtx) -> Result<LogsReport> {
    let m = instance::connect(&args.name)?;
    logs::logs(
        &m,
        logs::LogQuery {
            name: &args.name,
            grep: args.grep.as_deref(),
            offset: args.offset,
            lines: args.lines,
        },
    )
    .await
}
