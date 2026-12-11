use ai_studio_cli::{parse_args, run_cli};

#[tokio::main]
async fn main() {
    let parsed = match parse_args(std::env::args().skip(1)) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("Argument error: {e}");
            std::process::exit(2);
        }
    };

    if let Err(e) = run_cli(parsed).await {
        eprintln!("Error: {e}");
        std::process::exit(1);
    }
}
