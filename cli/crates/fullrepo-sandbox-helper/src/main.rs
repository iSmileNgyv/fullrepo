//! `fullrepo-helper` (file operations, JSON on standard input), `fullrepo-helper exec`,
//! `fullrepo-helper proxy`, `fullrepo-helper version`. See the library documentation.

fn main() {
    match std::env::args().nth(1).as_deref() {
        None => fullrepo_sandbox_helper::fsops::serve(),
        Some("exec") => std::process::exit(fullrepo_sandbox_helper::exec::run()),
        Some("proxy") => {
            if let Err(error) = fullrepo_sandbox_helper::proxy::run() {
                eprintln!("fullrepo: proxy: {error}");
                std::process::exit(1);
            }
        }
        Some("version") => println!("{}", fullrepo_sandbox_helper::VERSION),
        Some(other) => {
            eprintln!("fullrepo: unknown mode {other}");
            std::process::exit(2);
        }
    }
}
