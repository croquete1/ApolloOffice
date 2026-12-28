use std::path::Path;

fn generate(dir: &Path, args: &[&str]) {
    #[cfg(windows)]
    let binary = if Path::new(r"C:\Program Files\Git\usr\bin\openssl.exe").is_file() {
        r"C:\Program Files\Git\usr\bin\openssl.exe"
    } else {
        "openssl.exe"
    };
    #[cfg(not(windows))]
    let binary = "openssl";
    let out = std::process::Command::new(binary)
        .args(args)
        .current_dir(dir)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("OpenSSL for ephemeral TLS test certificates");
    assert!(
        out.status.success(),
        "OpenSSL certificate setup {}",
        out.status
    );
}

pub(crate) fn certificates(dir: &Path) {
    generate(
        dir,
        &[
            "req",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:prime256v1",
            "-x509",
            "-days",
            "1",
            "-nodes",
            "-subj",
            "/CN=Apollo Fixture CA",
            "-keyout",
            "root.key",
            "-out",
            "root.crt",
            "-addext",
            "basicConstraints=critical,CA:TRUE",
            "-addext",
            "keyUsage=critical,keyCertSign,cRLSign",
        ],
    );
    generate(
        dir,
        &[
            "req",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:prime256v1",
            "-new",
            "-nodes",
            "-subj",
            "/CN=Apollo Dashboard",
            "-keyout",
            "server.key",
            "-out",
            "server.csr",
        ],
    );
    std::fs::write(dir.join("server.ext"),"basicConstraints=critical,CA:FALSE\nsubjectAltName=IP:127.0.0.1\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\n").unwrap();
    generate(
        dir,
        &[
            "x509",
            "-req",
            "-days",
            "1",
            "-in",
            "server.csr",
            "-CA",
            "root.crt",
            "-CAkey",
            "root.key",
            "-set_serial",
            "17",
            "-out",
            "server.crt",
            "-extfile",
            "server.ext",
        ],
    );
}
