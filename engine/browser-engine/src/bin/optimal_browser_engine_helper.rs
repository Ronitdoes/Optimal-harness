fn main() {
    let code = optimal_browser_engine::run_browser(std::ptr::null_mut());
    if code != 0 {
        std::process::exit(code);
    }
}
