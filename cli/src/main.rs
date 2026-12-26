fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let args = if args.first().is_some_and(|s| s == "memory") {
        &args[1..]
    } else {
        &args[..]
    };
    if matches!(
        args.first().map(String::as_str),
        Some("--version" | "version" | "-V")
    ) {
        println!("userbank-memory {}", env!("CARGO_PKG_VERSION"));
    } else if args.first().is_some_and(|s| s == "hook") {
        // Hook failure must not block the host, echo private payloads or force another turn.
        println!(
            "{}",
            userbank_memory::work::hook(&args[1..]).unwrap_or_else(|_| serde_json::json!({}))
        );
    } else if let Err(message) = userbank_memory::agent::cli(args) {
        eprintln!("{message}");
        std::process::exit(1);
    }
}
