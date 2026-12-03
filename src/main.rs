fn main() {
    if patchfolio::git::credentials::maybe_run_helper_process() {
        return;
    }
    patchfolio::run();
}
