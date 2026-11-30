fn main() {
    if let Err(err) = oxdock::run() {
        eprintln!("{}", oxdock::flatten_chain(&err));
        std::process::exit(oxdock::process_exit_code(&err));
    }
}
