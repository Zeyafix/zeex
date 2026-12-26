use std::collections::BTreeSet;
use std::fmt::{self, Write as _};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use p256::ecdsa::signature::Signer;
use p256::ecdsa::{DerSignature, SigningKey as P256SigningKey};
use p256::elliptic_curve::zeroize::Zeroize;
use p256::pkcs8::{DecodePrivateKey, EncodePrivateKey, LineEnding};
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    Issuer, KeyIdMethod, KeyUsagePurpose, PKCS_ECDSA_P256_SHA256, PublicKeyData, SanType,
    SerialNumber, SignatureAlgorithm, SigningKey as RcgenSigningKey,
};
use rustls::ServerConfig;
use rustls::crypto::CryptoProvider;
use rustls::version::{TLS12, TLS13};
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use sha2::{Digest, Sha256};
use thiserror::Error;
use time::{Duration, OffsetDateTime};

pub const CA_CERT_FILE_NAME: &str = "ca-cert.pem";
pub const CA_KEY_FILE_NAME: &str = "ca-key.pem";

const CA_TEMP_DIR_NAME: &str = "temp";
const CA_COMMON_NAME: &str = "ZeEx Local Root CA";
const CA_ORGANIZATION: &str = "ZeEx";
const LEAF_COMMON_NAME: &str = "ZeEx Local Server";
const CA_VALIDITY_DAYS: i64 = 3650;
const LEAF_VALIDITY_DAYS: i64 = 30;
const LEAF_CLOCK_SKEW_MINUTES: i64 = 60;
const LEAF_RENEWAL_MARGIN_HOURS: i64 = 24;
const MAX_KEYGEN_ATTEMPTS: usize = 32;
const MAX_TEMP_FILE_ATTEMPTS: usize = 64;

static TEMP_FILE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Error)]
pub enum TlsError {
    #[error("TLS I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("unsafe TLS state path {path}: {reason}")]
    UnsafeStatePath { path: PathBuf, reason: String },

    #[error("incomplete CA state in {state_dir}: {reason}")]
    IncompleteCaState { state_dir: PathBuf, reason: String },

    #[error("corrupted persisted CA material: {detail}")]
    InvalidPersistedCa { detail: String },

    #[error("failed to generate cryptographic randomness: {detail}")]
    RandomFailure { detail: String },

    #[error("failed to generate private key: {detail}")]
    KeyGeneration { detail: String },

    #[error("failed to encode private key: {detail}")]
    KeyEncoding { detail: String },

    #[error("failed to generate X.509 certificate: {detail}")]
    CertificateGeneration { detail: String },

    #[error("failed to build rustls ServerConfig: {detail}")]
    ServerConfig { detail: String },
}

#[derive(Debug, Clone)]
pub struct LeafCertificateUpdate {
    pub reissued: bool,
    pub fingerprint_sha256: String,
    pub covered_ips: Vec<IpAddr>,
    pub cert_pem: String,
    pub server_config: Arc<ServerConfig>,
}

impl LeafCertificateUpdate {
    #[must_use]
    pub fn sha256_fingerprint(&self) -> &str {
        &self.fingerprint_sha256
    }
}

struct ActiveLeafCertificate {
    cert_pem: String,
    cert_der: CertificateDer<'static>,
    fingerprint_sha256: String,
    fingerprint_bytes: [u8; 32],
    covered_ips: Vec<IpAddr>,
    not_after: OffsetDateTime,
    server_config: Arc<ServerConfig>,
}

impl fmt::Debug for ActiveLeafCertificate {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ActiveLeafCertificate")
            .field("fingerprint_sha256", &self.fingerprint_sha256)
            .field("covered_ips", &self.covered_ips)
            .field("not_after", &self.not_after)
            .finish_non_exhaustive()
    }
}

struct P256KeyPair {
    signing_key: P256SigningKey,
    public_key_sec1: Vec<u8>,
}

impl fmt::Debug for P256KeyPair {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("P256KeyPair")
            .field("algorithm", &"ECDSA-P256-SHA256")
            .field("signing_key", &"[REDACTED]")
            .finish()
    }
}

impl P256KeyPair {
    fn from_signing_key(signing_key: P256SigningKey) -> Self {
        let public_key_sec1 = signing_key
            .verifying_key()
            .to_sec1_point(false)
            .as_bytes()
            .to_vec();
        Self {
            signing_key,
            public_key_sec1,
        }
    }

    fn generate() -> Result<Self, TlsError> {
        for _ in 0..MAX_KEYGEN_ATTEMPTS {
            let mut secret_bytes = [0_u8; 32];
            getrandom::fill(&mut secret_bytes).map_err(|error| TlsError::RandomFailure {
                detail: error.to_string(),
            })?;
            let parsed = P256SigningKey::from_slice(&secret_bytes);
            secret_bytes.zeroize();
            if let Ok(signing_key) = parsed {
                return Ok(Self::from_signing_key(signing_key));
            }
        }
        Err(TlsError::KeyGeneration {
            detail: String::from("exhausted attempts to generate valid P-256 signing key"),
        })
    }

    fn from_pkcs8_pem(pem_str: &str) -> Result<Self, TlsError> {
        let signing_key = P256SigningKey::from_pkcs8_pem(pem_str).map_err(|error| {
            TlsError::InvalidPersistedCa {
                detail: format!("failed to parse CA PKCS#8 private key: {error}"),
            }
        })?;
        Ok(Self::from_signing_key(signing_key))
    }

    fn to_pkcs8_pem(&self) -> Result<String, TlsError> {
        let pem = self
            .signing_key
            .to_pkcs8_pem(LineEnding::LF)
            .map_err(|error| TlsError::KeyEncoding {
                detail: error.to_string(),
            })?;
        Ok(pem.to_string())
    }

    fn to_private_key_der(&self) -> Result<PrivateKeyDer<'static>, TlsError> {
        let der = self
            .signing_key
            .to_pkcs8_der()
            .map_err(|error| TlsError::KeyEncoding {
                detail: error.to_string(),
            })?;
        Ok(PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
            der.as_bytes().to_vec(),
        )))
    }

    fn subject_key_identifier(&self) -> Vec<u8> {
        let spki = self.subject_public_key_info();
        let digest = Sha256::digest(&spki);
        digest.get(..20).unwrap_or(digest.as_slice()).to_vec()
    }
}

impl PublicKeyData for P256KeyPair {
    fn der_bytes(&self) -> &[u8] {
        &self.public_key_sec1
    }

    fn algorithm(&self) -> &'static SignatureAlgorithm {
        &PKCS_ECDSA_P256_SHA256
    }
}

impl RcgenSigningKey for P256KeyPair {
    fn sign(&self, msg: &[u8]) -> Result<Vec<u8>, rcgen::Error> {
        let signature: DerSignature = self
            .signing_key
            .try_sign(msg)
            .map_err(|_| rcgen::Error::KeyGenerationUnavailable)?;
        Ok(signature.as_bytes().to_vec())
    }
}

struct TempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[must_use]
pub fn default_crypto_provider() -> Arc<CryptoProvider> {
    Arc::new(rustls_rustcrypto::provider())
}

#[must_use]
pub fn sha256_fingerprint(der: &[u8]) -> String {
    let digest = Sha256::digest(der);
    let mut formatted = String::with_capacity(digest.len() * 3);
    for (index, byte) in digest.iter().enumerate() {
        if index > 0 {
            formatted.push(':');
        }
        let _ = write!(&mut formatted, "{byte:02X}");
    }
    formatted
}

fn generate_serial_number() -> Result<SerialNumber, TlsError> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).map_err(|error| TlsError::RandomFailure {
        detail: error.to_string(),
    })?;
    if let Some(first) = bytes.first_mut() {
        *first = (*first & 0x7f) | 0x40;
    }
    Ok(SerialNumber::from_slice(&bytes))
}

fn build_root_ca_distinguished_name() -> DistinguishedName {
    let mut dn = DistinguishedName::new();
    dn.push(DnType::OrganizationName, CA_ORGANIZATION);
    dn.push(DnType::CommonName, CA_COMMON_NAME);
    dn
}

fn build_root_ca_params(
    key_pair: &P256KeyPair,
    now: OffsetDateTime,
    serial_number: SerialNumber,
) -> CertificateParams {
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    params.distinguished_name = build_root_ca_distinguished_name();
    params.key_identifier_method = KeyIdMethod::PreSpecified(key_pair.subject_key_identifier());
    params.not_before = now - Duration::days(1);
    params.not_after = now + Duration::days(CA_VALIDITY_DAYS);
    params.serial_number = Some(serial_number);
    params
}

fn build_reloaded_ca_params(key_pair: &P256KeyPair) -> CertificateParams {
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    params.distinguished_name = build_root_ca_distinguished_name();
    params.key_identifier_method = KeyIdMethod::PreSpecified(key_pair.subject_key_identifier());
    params
}

fn canonical_leaf_ips(local_ips: &[IpAddr]) -> Vec<IpAddr> {
    let mut unique = BTreeSet::new();
    unique.insert(IpAddr::V4(Ipv4Addr::LOCALHOST));
    unique.insert(IpAddr::V6(Ipv6Addr::LOCALHOST));
    for &ip in local_ips {
        unique.insert(ip);
    }
    unique.into_iter().collect()
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

fn ensure_not_symlink(path: &Path) -> Result<bool, TlsError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(TlsError::UnsafeStatePath {
                    path: path.to_path_buf(),
                    reason: String::from("symbolic links are forbidden in TLS state directory"),
                });
            }
            Ok(true)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(TlsError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

#[cfg(unix)]
fn enforce_dir_permissions(path: &Path) -> Result<(), TlsError> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(|source| TlsError::Io {
        path: path.to_path_buf(),
        source,
    })
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)]
fn enforce_dir_permissions(_path: &Path) -> Result<(), TlsError> {
    Ok(())
}

#[cfg(unix)]
fn enforce_file_permissions(path: &Path, private: bool) -> Result<(), TlsError> {
    use std::os::unix::fs::PermissionsExt;
    let mode = if private { 0o600 } else { 0o644 };
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).map_err(|source| TlsError::Io {
        path: path.to_path_buf(),
        source,
    })
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)]
fn enforce_file_permissions(_path: &Path, _private: bool) -> Result<(), TlsError> {
    Ok(())
}

#[cfg(unix)]
fn open_unique_temp_file(path: &Path, private: bool) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    let mode = if private { 0o600 } else { 0o644 };
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)
}

#[cfg(not(unix))]
fn open_unique_temp_file(path: &Path, _private: bool) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

#[cfg(unix)]
fn sync_parent_directory(parent: &Path) {
    if let Ok(directory) = File::open(parent) {
        let _ = directory.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_parent_directory(_parent: &Path) {}

fn ensure_private_directory(path: &Path) -> Result<(), TlsError> {
    if ensure_not_symlink(path)? {
        let metadata = fs::metadata(path).map_err(|source| TlsError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        if !metadata.is_dir() {
            return Err(TlsError::UnsafeStatePath {
                path: path.to_path_buf(),
                reason: String::from("expected a directory"),
            });
        }
    } else {
        fs::create_dir_all(path).map_err(|source| TlsError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    }
    enforce_dir_permissions(path)
}

fn create_unique_temp_file(
    temp_dir: &Path,
    private: bool,
) -> Result<(TempFileGuard, File), TlsError> {
    let pid = process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());

    for _ in 0..MAX_TEMP_FILE_ATTEMPTS {
        let sequence = TEMP_FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let candidate = temp_dir.join(format!("tls-{pid}-{nanos}-{sequence}.tmp"));
        match open_unique_temp_file(&candidate, private) {
            Ok(file) => return Ok((TempFileGuard::new(candidate), file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(source) => {
                return Err(TlsError::Io {
                    path: candidate,
                    source,
                });
            }
        }
    }

    Err(TlsError::Io {
        path: temp_dir.to_path_buf(),
        source: io::Error::other("exhausted attempts to create unique temporary TLS file"),
    })
}

fn atomic_write_file(
    state_dir: &Path,
    target_path: &Path,
    bytes: &[u8],
    private: bool,
) -> Result<(), TlsError> {
    let _ = ensure_not_symlink(target_path)?;
    let temp_dir = state_dir.join(CA_TEMP_DIR_NAME);
    ensure_private_directory(&temp_dir)?;

    let (mut guard, mut file) = create_unique_temp_file(&temp_dir, private)?;
    file.write_all(bytes).map_err(|source| TlsError::Io {
        path: guard.path().to_path_buf(),
        source,
    })?;
    file.sync_all().map_err(|source| TlsError::Io {
        path: guard.path().to_path_buf(),
        source,
    })?;
    drop(file);

    enforce_file_permissions(guard.path(), private)?;
    fs::rename(guard.path(), target_path).map_err(|source| TlsError::Io {
        path: target_path.to_path_buf(),
        source,
    })?;
    guard.disarm();
    enforce_file_permissions(target_path, private)?;
    sync_parent_directory(state_dir);
    let _ = fs::remove_dir(&temp_dir);
    Ok(())
}

fn build_server_config(
    leaf_cert_der: CertificateDer<'static>,
    leaf_key_der: PrivateKeyDer<'static>,
) -> Result<Arc<ServerConfig>, TlsError> {
    let provider = default_crypto_provider();
    let config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13, &TLS12])
        .map_err(|error| TlsError::ServerConfig {
            detail: error.to_string(),
        })?
        .with_no_client_auth()
        .with_single_cert(vec![leaf_cert_der], leaf_key_der)
        .map_err(|error| TlsError::ServerConfig {
            detail: error.to_string(),
        })?;
    Ok(Arc::new(config))
}

struct GeneratedRootCa {
    issuer: Issuer<'static, P256KeyPair>,
    cert_pem: String,
    cert_der: CertificateDer<'static>,
    fingerprint_sha256: String,
}

fn generate_and_persist_root_ca(state_dir: &Path) -> Result<GeneratedRootCa, TlsError> {
    let key_pair = P256KeyPair::generate()?;
    let now = OffsetDateTime::now_utc();
    let serial_number = generate_serial_number()?;
    let ca_params = build_root_ca_params(&key_pair, now, serial_number);
    let certificate =
        ca_params
            .self_signed(&key_pair)
            .map_err(|error| TlsError::CertificateGeneration {
                detail: error.to_string(),
            })?;

    let cert_pem = certificate.pem();
    let key_pem = key_pair.to_pkcs8_pem()?;
    let cert_der = certificate.der().clone();
    let fingerprint_sha256 = sha256_fingerprint(cert_der.as_ref());

    atomic_write_file(
        state_dir,
        &state_dir.join(CA_KEY_FILE_NAME),
        key_pem.as_bytes(),
        true,
    )?;
    atomic_write_file(
        state_dir,
        &state_dir.join(CA_CERT_FILE_NAME),
        cert_pem.as_bytes(),
        false,
    )?;

    let issuer = Issuer::new(ca_params, key_pair);
    Ok(GeneratedRootCa {
        issuer,
        cert_pem,
        cert_der,
        fingerprint_sha256,
    })
}

fn load_persisted_root_ca(cert_path: &Path, key_path: &Path) -> Result<GeneratedRootCa, TlsError> {
    enforce_file_permissions(key_path, true)?;
    let cert_pem = fs::read_to_string(cert_path).map_err(|source| TlsError::Io {
        path: cert_path.to_path_buf(),
        source,
    })?;
    let key_pem = fs::read_to_string(key_path).map_err(|source| TlsError::Io {
        path: key_path.to_path_buf(),
        source,
    })?;

    let cert_der = CertificateDer::from_pem_slice(cert_pem.as_bytes()).map_err(|error| {
        TlsError::InvalidPersistedCa {
            detail: format!("failed to parse CA PEM certificate: {error}"),
        }
    })?;
    let key_pair = P256KeyPair::from_pkcs8_pem(&key_pem)?;
    let expected_spki = key_pair.subject_public_key_info();
    if !contains_subslice(cert_der.as_ref(), &expected_spki) {
        return Err(TlsError::InvalidPersistedCa {
            detail: String::from("persisted CA certificate does not match persisted CA key"),
        });
    }

    let fingerprint_sha256 = sha256_fingerprint(cert_der.as_ref());
    let ca_params = build_reloaded_ca_params(&key_pair);
    let issuer = Issuer::new(ca_params, key_pair);

    Ok(GeneratedRootCa {
        issuer,
        cert_pem,
        cert_der,
        fingerprint_sha256,
    })
}

pub struct TlsCertificateManager {
    state_dir: PathBuf,
    ca_issuer: Issuer<'static, P256KeyPair>,
    ca_cert_pem: String,
    ca_cert_der: CertificateDer<'static>,
    ca_fingerprint_sha256: String,
    active_leaf: Option<ActiveLeafCertificate>,
}

impl fmt::Debug for TlsCertificateManager {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TlsCertificateManager")
            .field("state_dir", &self.state_dir)
            .field("ca_fingerprint_sha256", &self.ca_fingerprint_sha256)
            .field("active_leaf", &self.active_leaf)
            .finish_non_exhaustive()
    }
}

impl TlsCertificateManager {
    pub fn load_or_create(state_dir: impl Into<PathBuf>) -> Result<Self, TlsError> {
        let state_dir = state_dir.into();
        ensure_private_directory(&state_dir)?;

        let cert_path = state_dir.join(CA_CERT_FILE_NAME);
        let key_path = state_dir.join(CA_KEY_FILE_NAME);
        let cert_exists = ensure_not_symlink(&cert_path)?;
        let key_exists = ensure_not_symlink(&key_path)?;

        let root_ca = match (cert_exists, key_exists) {
            (true, true) => load_persisted_root_ca(&cert_path, &key_path)?,
            (false, false) => generate_and_persist_root_ca(&state_dir)?,
            (true, false) => {
                return Err(TlsError::IncompleteCaState {
                    state_dir,
                    reason: format!("{CA_CERT_FILE_NAME} exists without {CA_KEY_FILE_NAME}"),
                });
            }
            (false, true) => {
                return Err(TlsError::IncompleteCaState {
                    state_dir,
                    reason: format!("{CA_KEY_FILE_NAME} exists without {CA_CERT_FILE_NAME}"),
                });
            }
        };

        Ok(Self {
            state_dir,
            ca_issuer: root_ca.issuer,
            ca_cert_pem: root_ca.cert_pem,
            ca_cert_der: root_ca.cert_der,
            ca_fingerprint_sha256: root_ca.fingerprint_sha256,
            active_leaf: None,
        })
    }

    pub fn regenerate_root_ca(&mut self) -> Result<String, TlsError> {
        ensure_private_directory(&self.state_dir)?;
        let root_ca = generate_and_persist_root_ca(&self.state_dir)?;
        self.ca_issuer = root_ca.issuer;
        self.ca_cert_pem = root_ca.cert_pem;
        self.ca_cert_der = root_ca.cert_der;
        self.ca_fingerprint_sha256 = root_ca.fingerprint_sha256;
        self.active_leaf = None;
        Ok(self.ca_fingerprint_sha256.clone())
    }

    #[must_use]
    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    #[must_use]
    pub fn ca_cert_path(&self) -> PathBuf {
        self.state_dir.join(CA_CERT_FILE_NAME)
    }

    #[must_use]
    pub fn ca_key_path(&self) -> PathBuf {
        self.state_dir.join(CA_KEY_FILE_NAME)
    }

    #[must_use]
    pub fn ca_cert_pem(&self) -> &str {
        &self.ca_cert_pem
    }

    #[must_use]
    pub fn ca_cert_der(&self) -> &CertificateDer<'static> {
        &self.ca_cert_der
    }

    #[must_use]
    pub fn ca_sha256_fingerprint(&self) -> &str {
        &self.ca_fingerprint_sha256
    }

    #[must_use]
    pub fn leaf_sha256_fingerprint(&self) -> Option<&str> {
        self.active_leaf
            .as_ref()
            .map(|leaf| leaf.fingerprint_sha256.as_str())
    }

    #[must_use]
    pub fn leaf_sha256_bytes(&self) -> Option<[u8; 32]> {
        self.active_leaf.as_ref().map(|leaf| leaf.fingerprint_bytes)
    }

    #[must_use]
    pub fn active_leaf_cert_pem(&self) -> Option<&str> {
        self.active_leaf.as_ref().map(|leaf| leaf.cert_pem.as_str())
    }

    #[must_use]
    pub fn active_leaf_cert_der(&self) -> Option<&CertificateDer<'static>> {
        self.active_leaf.as_ref().map(|leaf| &leaf.cert_der)
    }

    #[must_use]
    pub fn active_leaf_ips(&self) -> Option<&[IpAddr]> {
        self.active_leaf
            .as_ref()
            .map(|leaf| leaf.covered_ips.as_slice())
    }

    #[must_use]
    pub fn server_config(&self) -> Option<Arc<ServerConfig>> {
        self.active_leaf
            .as_ref()
            .map(|leaf| Arc::clone(&leaf.server_config))
    }

    pub fn ensure_leaf_for_ips(
        &mut self,
        local_ips: &[IpAddr],
    ) -> Result<LeafCertificateUpdate, TlsError> {
        let target_ips = canonical_leaf_ips(local_ips);
        let renewal_threshold =
            OffsetDateTime::now_utc() + Duration::hours(LEAF_RENEWAL_MARGIN_HOURS);
        if let Some(active) = &self.active_leaf
            && active.covered_ips == target_ips
            && active.not_after > renewal_threshold
        {
            return Ok(LeafCertificateUpdate {
                reissued: false,
                fingerprint_sha256: active.fingerprint_sha256.clone(),
                covered_ips: active.covered_ips.clone(),
                cert_pem: active.cert_pem.clone(),
                server_config: Arc::clone(&active.server_config),
            });
        }

        self.mint_leaf_for_canonical_ips(target_ips)
    }

    pub fn reissue_leaf_for_ips(
        &mut self,
        local_ips: &[IpAddr],
    ) -> Result<LeafCertificateUpdate, TlsError> {
        let target_ips = canonical_leaf_ips(local_ips);
        self.mint_leaf_for_canonical_ips(target_ips)
    }

    fn mint_leaf_for_canonical_ips(
        &mut self,
        covered_ips: Vec<IpAddr>,
    ) -> Result<LeafCertificateUpdate, TlsError> {
        let leaf_key = P256KeyPair::generate()?;
        let now = OffsetDateTime::now_utc();
        let not_before = now - Duration::minutes(LEAF_CLOCK_SKEW_MINUTES);
        let not_after = now + Duration::days(LEAF_VALIDITY_DAYS);
        let serial_number = generate_serial_number()?;

        let mut leaf_params = CertificateParams::default();
        leaf_params.is_ca = IsCa::NoCa;
        leaf_params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        leaf_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        leaf_params.use_authority_key_identifier_extension = true;
        leaf_params.key_identifier_method =
            KeyIdMethod::PreSpecified(leaf_key.subject_key_identifier());
        leaf_params.not_before = not_before;
        leaf_params.not_after = not_after;
        leaf_params.serial_number = Some(serial_number);

        let mut dn = DistinguishedName::new();
        dn.push(DnType::OrganizationName, CA_ORGANIZATION);
        dn.push(DnType::CommonName, LEAF_COMMON_NAME);
        leaf_params.distinguished_name = dn;

        let localhost_dns = "localhost".try_into().map_err(|error: rcgen::Error| {
            TlsError::CertificateGeneration {
                detail: error.to_string(),
            }
        })?;
        let mut sans = Vec::with_capacity(covered_ips.len() + 1);
        sans.push(SanType::DnsName(localhost_dns));
        for &ip in &covered_ips {
            sans.push(SanType::IpAddress(ip));
        }
        leaf_params.subject_alt_names = sans;

        let leaf_cert = leaf_params
            .signed_by(&leaf_key, &self.ca_issuer)
            .map_err(|error| TlsError::CertificateGeneration {
                detail: error.to_string(),
            })?;

        let cert_pem = leaf_cert.pem();
        let cert_der = leaf_cert.der().clone();
        let fingerprint_bytes: [u8; 32] = Sha256::digest(cert_der.as_ref()).into();
        let fingerprint_sha256 = sha256_fingerprint(cert_der.as_ref());
        let leaf_key_der = leaf_key.to_private_key_der()?;
        let server_config = build_server_config(cert_der.clone(), leaf_key_der)?;

        let update = LeafCertificateUpdate {
            reissued: true,
            fingerprint_sha256: fingerprint_sha256.clone(),
            covered_ips: covered_ips.clone(),
            cert_pem: cert_pem.clone(),
            server_config: Arc::clone(&server_config),
        };

        self.active_leaf = Some(ActiveLeafCertificate {
            cert_pem,
            cert_der,
            fingerprint_sha256,
            fingerprint_bytes,
            covered_ips,
            not_after,
            server_config,
        });

        Ok(update)
    }
}
