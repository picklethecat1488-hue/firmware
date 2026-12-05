pub fn bad_def_err(x: u8) -> Result<(), platform::cli::DefStr> {
    platform::def_err!("code {}", x)
}
