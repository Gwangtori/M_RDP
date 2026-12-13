//! TLS 인증서. 처음 실행할 때 자체 서명 RSA 인증서를 만들어 데이터 폴더에 둔다.
//! macOS에 기본으로 있는 /usr/bin/openssl(LibreSSL)을 쓰므로 추가 설치가 필요 없다.
//! (CredSSP/NLA 호환성을 위해 RSA 2048을 쓴다)

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Command;

use anyhow::{bail, Context as _};
use ironrdp_server::TlsIdentityCtx;

const OPENSSL: &str = "/usr/bin/openssl";

pub fn load_or_create_identity(dir: &Path) -> anyhow::Result<TlsIdentityCtx> {
    let cert = dir.join("cert.pem");
    let key = dir.join("key.pem");
    if !cert.exists() || !key.exists() {
        create(dir)?;
    }
    TlsIdentityCtx::init_from_paths(&cert, &key).context("인증서를 읽지 못했습니다")
}

fn create(dir: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir)?;
    let host = Command::new("/usr/sbin/scutil")
        .args(["--get", "LocalHostName"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "M_RDP".to_owned());
    let subject = format!("/CN={host}.local");
    // rustls는 X.509 v3 인증서만 받는다 → 확장 필드를 넣어 v3로 만든다.
    let san = format!("subjectAltName=DNS:{host}.local,DNS:{host},DNS:localhost");
    let key = dir.join("key.pem");
    let status = Command::new(OPENSSL)
        .args(["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-sha256", "-days", "3650"])
        .arg("-keyout")
        .arg(&key)
        .arg("-out")
        .arg(dir.join("cert.pem"))
        .args(["-subj", &subject])
        .args(["-addext", &san])
        .args(["-addext", "keyUsage=critical,digitalSignature,keyEncipherment"])
        .args(["-addext", "extendedKeyUsage=serverAuth"])
        .output()
        .context("openssl 실행 실패")?;
    if !status.status.success() {
        bail!("인증서 생성 실패: {}", String::from_utf8_lossy(&status.stderr));
    }
    // 개인 키는 본인만 읽을 수 있게
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600))?;
    Ok(())
}

/// Windows 인증서 창의 "지문"(SHA-1)과 같은 형식: "AB:CD:..."
pub fn fingerprint(dir: &Path) -> anyhow::Result<String> {
    let out = Command::new(OPENSSL)
        .args(["x509", "-noout", "-fingerprint", "-sha1", "-in"])
        .arg(dir.join("cert.pem"))
        .output()?;
    let s = String::from_utf8(out.stdout)?;
    let fp = s.trim().rsplit('=').next().unwrap_or_default().to_owned();
    if fp.is_empty() {
        bail!("no fingerprint");
    }
    Ok(fp)
}
