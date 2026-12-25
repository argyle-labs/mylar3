plugin_toolkit::instrument::bootstrap!();
use mylar3::{Mylar3Backend, Mylar3Media};
use plugin_toolkit::plugin::Plugin;

fn main() -> plugin_toolkit::anyhow::Result<()> {
    Plugin::named("mylar3")
        .version(env!("CARGO_PKG_VERSION"))
        .service(Mylar3Backend::new("mylar3"))
        .media(Mylar3Media)
        .tools(["mylar3."])
        .serve()
}
