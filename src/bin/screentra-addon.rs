//! `screentra-addon`: keygen, pack, sign, validate, verify and revoke for add-on
//! packages (format v2).  Shares the server's verifier module so a package that
//! verifies here verifies on the server.

#[path = "../addon_pkg/mod.rs"]
mod addon_pkg;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match addon_pkg::cli::run(&args) {
        Ok(output) => println!("{output}"),
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(1);
        }
    }
}
