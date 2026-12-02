//! `cargo run --example wat2wasm -- in.wat out.wasm` — used to regenerate checked-in test providers.
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let [_, input, output] = &args[..] else {
        eprintln!("usage: wat2wasm IN.wat OUT.wasm");
        std::process::exit(2);
    };
    let wasm = wat::parse_file(input).expect("valid WAT");
    std::fs::write(output, wasm).expect("write output");
}
