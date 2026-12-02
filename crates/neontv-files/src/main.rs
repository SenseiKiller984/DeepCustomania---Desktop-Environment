use clap::Parser;

fn main() -> anyhow::Result<()> {
    neontv_files::main_with_args(neontv_files::Args::parse())
}
