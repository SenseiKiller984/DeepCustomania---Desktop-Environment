use clap::Parser;

fn main() -> anyhow::Result<()> {
    neontv_sound::main_with_args(neontv_sound::Args::parse())
}
