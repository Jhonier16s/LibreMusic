pub(crate) mod library;
pub(crate) mod player;
pub(crate) mod remote;

fn listen_url(base: &str, id: &str) -> Result<String, String> {
    if id.len() != 36 || !id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
        return Err("Sesión temporal no válida".into());
    }
    Ok(format!("{base}/remote/listen/{id}"))
}
