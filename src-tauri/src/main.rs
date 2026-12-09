#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    let args = std::env::args_os().collect::<Vec<_>>();
    if args
        .get(1)
        .is_some_and(|arg| arg == "--verify-oauth-config")
    {
        if args.len() != 2 {
            eprintln!("Usage: satchel --verify-oauth-config");
            std::process::exit(2);
        }
        let valid = satchel_lib::utils::oauth::OAuthProvider::Gmail
            .load_config()
            .is_ok_and(|config| config.client_secret.is_some());
        if !valid {
            eprintln!("Missing Google Desktop app client configuration in the release binary");
            std::process::exit(1);
        }
        println!("Verified Google desktop OAuth build configuration");
        return;
    }
    satchel_lib::run();
}
