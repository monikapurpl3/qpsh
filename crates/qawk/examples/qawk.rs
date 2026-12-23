//! Standalone runner for benchmarking: `cargo run --release --example qawk -- 'prog' file`.
fn main() {
    let args: Vec<String> = std::iter::once("awk".to_string()).chain(std::env::args().skip(1)).collect();
    let cwd = std::env::current_dir().unwrap_or_default();
    let env: Vec<(String, String)> = std::env::vars().collect();
    let mut stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    let mut stderr = std::io::stderr();
    let mut ctx = qcore::Ctx {
        stdin: &mut stdin,
        stdout: &mut stdout,
        stderr: &mut stderr,
        cwd: &cwd,
        env: &env,
        stdout_tty: false,
        stdin_tty: false,
        host: &qcore::NullHost,
    };
    let code = qawk::APPLETS[0].1(&args, &mut ctx);
    std::process::exit(code);
}
