use clap::Parser;

fn main() -> anyhow::Result<()> {
    neontv_settings::main_with_args(neontv_settings::Args::parse())
}
