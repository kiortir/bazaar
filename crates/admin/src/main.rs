//! Точка входа `kiotalk-admin`; вся логика — в библиотеке крейта.

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(kiotalk_admin::run(&arguments));
}
