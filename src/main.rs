fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let exe = std::env::current_exe().ok();
    if freehand::cli::opened_as_app(exe.as_deref(), &args) {
        args = vec!["app".to_string()];
    }
    std::process::exit(freehand::cli::main(args));
}
