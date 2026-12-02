use clap::Parser;

fn main() -> anyhow::Result<()> {
    neontv_polkit::main_with_args(neontv_polkit::Args::parse())
}
