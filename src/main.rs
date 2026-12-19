fn main() {
    if let Err(error) = huetui::cli::run() {
        let io = error.downcast_ref::<std::io::Error>();
        if io.is_some_and(|e| e.kind() == std::io::ErrorKind::BrokenPipe) {
            return; // e.g. huetui list | head
        }
        eprintln!("huetui: {error:#}");
        std::process::exit(1);
    }
}
