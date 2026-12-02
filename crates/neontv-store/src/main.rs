use clap::Parser;

fn main() -> anyhow::Result<()> {
    neontv_store::main_with_args(neontv_store::Args::parse())
}
