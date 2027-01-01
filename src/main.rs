plugin_toolkit::instrument::bootstrap!();
use mylar3::{Mylar3Backend, Mylar3Diagnostics, Mylar3Media};
use plugin_toolkit::plugin::PluginServer;

fn main() -> plugin_toolkit::anyhow::Result<()> {
    PluginServer::named("mylar3", plugin_toolkit::plugin_version!())
        .service(Mylar3Backend::new("mylar3"))
        .media(Mylar3Media)
        .diagnostics(Mylar3Diagnostics)
        .instance_config::<mylar3::instance::Mylar3Instance>()
        .tools(["mylar3."])
        .serve()
}
