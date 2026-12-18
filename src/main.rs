fn main() {
    // SAFETY: before threads, plugins, the async runtime or any command.
    // A terminal credential belongs to the registering process only.
    unsafe {
        std::env::remove_var("OSC7577_TOKEN");
        std::env::remove_var("PROGRAM_RESUME_TOKEN");
    }
    let args: Vec<String> = std::env::args().collect();
    if matches!(args.get(1).map(String::as_str), Some("--version" | "-V")) && args.len() == 2 {
        println!(
            "octoloop {} ({} {})",
            env!("CARGO_PKG_VERSION"),
            env!("OCTOLOOP_GIT_HASH"),
            env!("OCTOLOOP_GIT_DATE"),
        );
        return;
    }
    match octoloop::cmd::dispatch(args) {
        Ok(Some(code)) => std::process::exit(code),
        Ok(None) => {
            // Bare `octoloop` prints the OLP command index.
            let code = octoloop::cmd::olp::run(&["--help".to_string()]);
            std::process::exit(code);
        }
        Err(err) => {
            eprintln!("octoloop: {err}");
            std::process::exit(1);
        }
    }
}
