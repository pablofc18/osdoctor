fn main() {
    let args: Vec<_> = std::env::args_os().collect();
    let status = osdoctor::checks::packages::orphan_query_worker(args.get(1..).unwrap_or_default())
        .unwrap_or_else(|| osdoctor::cli::run_os(args));
    std::process::exit(status);
}
