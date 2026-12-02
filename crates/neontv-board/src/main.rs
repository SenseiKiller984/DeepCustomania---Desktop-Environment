use clap::Parser;

fn main() -> anyhow::Result<()> {
    neontv_board::main_with_args(neontv_board::Args::parse())
}
