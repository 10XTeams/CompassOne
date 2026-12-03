//! HTTPS:本机生成的自签证书(ECDSA P-256),存在配置目录里反复用。
//!
//! 局域网里拿不到受信任的证书,自签证书挡不住主动的中间人(手机上照样会点「继续访问」),
//! 但能挡住同一网络里的被动嗅探:token、验证码、屏幕内容、发出去的命令都不再明文过网。
//!
//! 证书里的 IP(SAN)要覆盖二维码上的地址,iOS 还要求有效期不超过 825 天、带 serverAuth 用途;
//! 地址变了或快过期就换一张(手机上会重新提示一次证书不受信任)。证书 DER 是手写的,不引入 rcgen。

use std::io;
use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use serde::{Deserialize, Serialize};

/// 证书有效期
const VALIDITY: Duration = Duration::from_secs(365 * 24 * 3600);
/// 剩这么久就提前换
const RENEW_BEFORE: Duration = Duration::from_secs(30 * 24 * 3600);
/// 往前留一点,免得手机时钟比电脑慢时显示「尚未生效」
const BACKDATE: Duration = Duration::from_secs(24 * 3600);

/// 一张证书和它的私钥(都是 DER)
pub struct Identity {
    pub cert: Vec<u8>,
    /// PKCS#8
    pub key: Vec<u8>,
    /// 证书覆盖的 IP
    pub ips: Vec<Ipv4Addr>,
    /// 到期时间(Unix 秒)
    pub not_after: u64,
}

impl Identity {
    /// 能给 `ip` 用,且不会很快过期
    pub fn covers(&self, ip: Ipv4Addr) -> bool {
        self.ips.contains(&ip) && now_secs() + RENEW_BEFORE.as_secs() < self.not_after
    }

    pub fn server_config(&self) -> io::Result<Arc<rustls::ServerConfig>> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(io::Error::other)?
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from(self.cert.clone())],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.key.clone())),
            )
            .map_err(io::Error::other)?;
        Ok(Arc::new(config))
    }
}

/// 存盘格式:`<dir>/remote-tls.json`,只有本人可读
#[derive(Serialize, Deserialize)]
struct Stored {
    cert: String,
    key: String,
    ips: Vec<Ipv4Addr>,
    not_after: u64,
}

const FILE: &str = "remote-tls.json";

/// 读出存好的证书;不覆盖 `ips` 里的地址或快过期了,就为 `ips` 新生成一张并存下
pub fn load_or_create(dir: &Path, ips: &[Ipv4Addr]) -> io::Result<Identity> {
    let path = dir.join(FILE);
    let stored = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice::<Stored>(&b).ok()).and_then(|s| {
        Some(Identity { cert: unhex(&s.cert)?, key: unhex(&s.key)?, ips: s.ips, not_after: s.not_after })
    });
    if let Some(id) = stored {
        if ips.iter().all(|ip| id.covers(*ip)) {
            return Ok(id);
        }
    }
    let id = generate(ips)?;
    std::fs::create_dir_all(dir)?;
    let json = serde_json::to_vec_pretty(&Stored { cert: hex(&id.cert), key: hex(&id.key), ips: id.ips.clone(), not_after: id.not_after })
        .map_err(io::Error::other)?;
    write_private(&path, &json)?;
    Ok(id)
}

#[cfg(unix)]
fn write_private(path: &Path, data: &[u8]) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?;
    // 文件早就存在时 mode 不生效,补一刀
    f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    f.write_all(data)
}

#[cfg(not(unix))]
fn write_private(path: &Path, data: &[u8]) -> io::Result<()> {
    std::fs::write(path, data)
}

/// 新生成一张覆盖 `ips`(外加 127.0.0.1)的自签证书
pub fn generate(ips: &[Ipv4Addr]) -> io::Result<Identity> {
    let rng = SystemRandom::new();
    fn fail(e: impl std::fmt::Display) -> io::Error {
        io::Error::other(format!("ring: {e}"))
    }
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).map_err(fail)?;
    let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng).map_err(fail)?;

    let mut ips: Vec<Ipv4Addr> = ips.to_vec();
    if !ips.contains(&Ipv4Addr::LOCALHOST) {
        ips.push(Ipv4Addr::LOCALHOST);
    }
    let now = now_secs();
    let not_before = now - BACKDATE.as_secs();
    let not_after = now + VALIDITY.as_secs();
    let mut serial = [0u8; 16];
    rng.fill(&mut serial).map_err(fail)?;
    serial[0] = (serial[0] & 0x7f) | 0x40; // 正数,且没有前导零

    let tbs = tbs_certificate(&serial, &ips, not_before, not_after, pair.public_key().as_ref());
    let sig = pair.sign(&rng, &tbs).map_err(fail)?;
    let cert = seq(&[&tbs, &ECDSA_SHA256, &bit_string(sig.as_ref())]);
    Ok(Identity { cert, key: pkcs8.as_ref().to_vec(), ips, not_after })
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

// ---- DER ----

/// AlgorithmIdentifier ecdsa-with-SHA256(1.2.840.10045.4.3.2),不带参数
const ECDSA_SHA256: [u8; 12] = [0x30, 0x0a, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02];

fn tbs_certificate(serial: &[u8], ips: &[Ipv4Addr], not_before: u64, not_after: u64, public_point: &[u8]) -> Vec<u8> {
    let version = tlv(0xa0, &tlv(0x02, &[2])); // v3
    let name = seq(&[&tlv(0x31, &seq(&[&oid(&[0x55, 0x04, 0x03]), &tlv(0x0c, b"CompassOne")]))]);
    let validity = seq(&[&time(not_before), &time(not_after)]);
    // SubjectPublicKeyInfo:id-ecPublicKey + prime256v1
    let spki = seq(&[
        &seq(&[&oid(&[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01]), &oid(&[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07])]),
        &bit_string(public_point),
    ]);
    let mut names: Vec<Vec<u8>> = ips.iter().map(|ip| tlv(0x87, &ip.octets())).collect();
    names.push(tlv(0x82, b"localhost"));
    let san = seq(&names.iter().map(Vec::as_slice).collect::<Vec<_>>());
    let extensions = tlv(
        0xa3,
        &seq(&[
            // basicConstraints:不是 CA(关键扩展)
            &seq(&[&oid(&[0x55, 0x1d, 0x13]), &tlv(0x01, &[0xff]), &tlv(0x04, &seq(&[]))]),
            // extKeyUsage:serverAuth
            &seq(&[&oid(&[0x55, 0x1d, 0x25]), &tlv(0x04, &seq(&[&oid(&[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01])]))]),
            // subjectAltName
            &seq(&[&oid(&[0x55, 0x1d, 0x11]), &tlv(0x04, &san)]),
        ]),
    );
    seq(&[&version, &tlv(0x02, serial), &ECDSA_SHA256, &name, &validity, &name, &spki, &extensions])
}

fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let n = content.len();
    if n < 0x80 {
        out.push(n as u8);
    } else {
        let bytes: Vec<u8> = n.to_be_bytes().into_iter().skip_while(|b| *b == 0).collect();
        out.push(0x80 | bytes.len() as u8);
        out.extend(bytes);
    }
    out.extend_from_slice(content);
    out
}

fn seq(items: &[&[u8]]) -> Vec<u8> {
    tlv(0x30, &items.concat())
}

fn oid(encoded: &[u8]) -> Vec<u8> {
    tlv(0x06, encoded)
}

fn bit_string(bits: &[u8]) -> Vec<u8> {
    tlv(0x03, &[&[0u8][..], bits].concat())
}

/// 2050 年前用 UTCTime,之后 GeneralizedTime(RFC 5280 的要求)
fn time(secs: u64) -> Vec<u8> {
    let (y, mo, d) = civil_from_days((secs / 86400) as i64);
    let rest = secs % 86400;
    let (h, mi, s) = (rest / 3600, rest % 3600 / 60, rest % 60);
    if y < 2050 {
        tlv(0x17, format!("{:02}{mo:02}{d:02}{h:02}{mi:02}{s:02}Z", y % 100).as_bytes())
    } else {
        tlv(0x18, format!("{y:04}{mo:02}{d:02}{h:02}{mi:02}{s:02}Z").as_bytes())
    }
}

/// 1970-01-01 起的天数 → 公历年月日(Howard Hinnant 的算法)
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_convert() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_454), (2026, 1, 1));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
        assert_eq!(time(0), tlv(0x17, b"700101000000Z"));
        assert_eq!(time(2_524_608_000), tlv(0x18, b"20500101000000Z"));
    }

    #[test]
    fn der_lengths() {
        assert_eq!(tlv(0x04, &[0; 3])[..2], [0x04, 3]);
        assert_eq!(tlv(0x04, &[0; 200])[..3], [0x04, 0x81, 200]);
        assert_eq!(tlv(0x04, &[0; 300])[..4], [0x04, 0x82, 0x01, 0x2c]);
    }

    #[test]
    fn certificate_parses_and_loads() {
        let ip = Ipv4Addr::new(192, 168, 1, 23);
        let id = generate(&[ip]).unwrap();
        assert!(id.covers(ip) && id.covers(Ipv4Addr::LOCALHOST));
        assert!(!id.covers(Ipv4Addr::new(10, 0, 0, 1)));
        // webpki 解析严格:结构不对这里就会报错
        let der = CertificateDer::from(id.cert.clone());
        let ee = webpki::EndEntityCert::try_from(&der).expect("证书 DER 能被 webpki 解析");
        assert!(ee.verify_is_valid_for_subject_name(&rustls::pki_types::ServerName::IpAddress(ip.into())).is_ok());
        id.server_config().expect("rustls 接受这对证书和私钥");
    }

    #[test]
    fn stored_identity_is_reused_until_address_changes() {
        let dir = std::env::temp_dir().join(format!("vg-remote-tls-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let a = Ipv4Addr::new(192, 168, 1, 23);
        let first = load_or_create(&dir, &[a]).unwrap();
        let again = load_or_create(&dir, &[a]).unwrap();
        assert_eq!(first.cert, again.cert);
        let moved = load_or_create(&dir, &[Ipv4Addr::new(10, 0, 0, 5)]).unwrap();
        assert_ne!(first.cert, moved.cert);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join(FILE)).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
