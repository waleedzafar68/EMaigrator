//! The master key in Azure Key Vault. It never leaves the vault: only data keys go there and back.
//! No text here holds the address of the key, a tenant, a client or a token.

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use azure_core::{
    credentials::TokenCredential,
    error::ErrorKind,
    http::{ClientOptions, ExponentialRetryOptions, Response, RetryOptions, Transport, Url},
};
use azure_identity::{
    ClientAssertionCredentialOptions, ClientSecretCredential, ClientSecretCredentialOptions,
    ManagedIdentityCredential, ManagedIdentityCredentialOptions, UserAssignedId,
    WorkloadIdentityCredential, WorkloadIdentityCredentialOptions,
};
use azure_security_keyvault_keys::{
    KeyClient, KeyClientOptions, ResourceExt as _, ResourceId,
    models::{
        EncryptionAlgorithm, KeyClientWrapKeyOptions, KeyOperationParameters, KeyOperationResult,
    },
};
use zeroize::Zeroizing;

use crate::secrets::{KeyWrapper, SecretError, does_not_open, is_local_id, is_version, random};

/// For one wrap or unwrap with its sign-in and its retries. A start needs two.
const LIMIT: Duration = Duration::from_secs(10);
const RETRIES: u32 = 3;

/// Who signs in.
pub(crate) struct SignIn {
    pub name: &'static str,
    /// For a person whose sign-in fails. Names a variable only when it is set or has to be.
    check: &'static str,
    credential: Arc<dyn TokenCredential>,
}

pub(crate) struct KeyVault {
    client: KeyClient,
    /// Of the sign-in.
    check: &'static str,
    name: String,
    /// The key id. Pinned: a rotation at the vault counts from the next start.
    version: String,
}

fn refused(problem: &str) -> SecretError {
    SecretError::Config(format!("secrets.key_url: {problem}"))
}

/// `https`, the collection `keys`, a name, perhaps a version, and nothing else. The host is not
/// checked here: the client sends no token to a host outside the domain that asks for it.
fn parse(key_url: &str) -> Option<ResourceId> {
    let url = Url::parse(key_url).ok()?;
    let id = ResourceId::try_from(&url).ok()?;
    let version = id.version.iter().map(|version| format!("/{version}"));
    let whole = format!("{}/keys/{}", id.vault_url, id.name) + &version.collect::<String>();
    let is_plain = url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.as_str().trim_end_matches('/') == whole
        && id.version.as_deref().is_none_or(is_version);
    is_plain.then_some(id)
}

/// A code is a word of the service. Anything else can be a text of any length from anywhere.
fn is_code(code: &str) -> bool {
    let is_plain = |byte: u8| byte.is_ascii_alphanumeric() || b"._-".contains(&byte);
    (1..=60).contains(&code.len()) && code.bytes().all(is_plain)
}

/// Never `Broken`: a proxy or a gateway can answer with any status, and the runner gives up a mailbox
/// for `Broken`. The texts of the crates name the vault and the client, so none is passed on.
fn failed(error: &azure_core::Error, check: &str) -> SecretError {
    let mut cause = error;
    let signs_in = matches!(error.kind(), ErrorKind::Credential);
    while matches!(cause.kind(), ErrorKind::Credential)
        && let Some(inner) = cause.downcast_ref()
    {
        cause = inner;
    }
    let status = cause.http_status().map(u16::from);
    let what = if signs_in { "sign-in" } else { "key vault" };
    let reason = match cause.kind() {
        ErrorKind::HttpResponse { error_code, .. } => {
            let code = error_code.as_deref().filter(|code| is_code(code));
            code.unwrap_or("an answer without a code").to_owned()
        }
        kind => kind.to_string(),
    };
    tracing::warn!(status, "the {what} of Azure failed: {reason}");
    match (cause.kind(), status) {
        // Also the answer of something on the way, such as a proxy.
        (ErrorKind::Connection | ErrorKind::Io | ErrorKind::DataConversion, _)
        | (_, Some(300..400 | 407 | 408 | 429 | 500..)) => SecretError::Unavailable,
        _ if signs_in => refused(&format!(
            "Azure refused the sign-in of this program, check {check}"
        )),
        // The client itself: the answer names a service of another domain, so it gets no token.
        (ErrorKind::Other, _) => refused(
            "this host is no key vault, use the address that Azure shows for the key, without a \
             private name or an IP address",
        ),
        (_, Some(400)) => refused(
            "the key vault cannot use this key or these bytes, use an RSA key of 2048 bits or more",
        ),
        (_, Some(401)) => refused(&format!(
            "the key vault does not know the identity of this program. It must be of the tenant of the \
             vault, check {check}"
        )),
        (_, Some(404)) => refused("this key, or this version of it, is not there"),
        _ => refused(
            "the key vault refused the request. The sign-in needs the role Key Vault Crypto Service \
             Encryption User or the right to wrap and unwrap, the network rules of the vault must let \
             this program in, and the version of the key must be enabled and not expired",
        ),
    }
}

/// A client of our own, because the crates panic when theirs cannot be built, for example without the
/// certificates of the system. `is_local`: the metadata address of a machine, which no proxy may see.
fn http(is_local: bool) -> Result<reqwest::Client, SecretError> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(LIMIT);
    let client = if is_local { client.no_proxy() } else { client };
    client.build().map_err(|_| {
        SecretError::Config("secrets.mode: the HTTP client for Azure could not be set up".into())
    })
}

/// Of the vault and of each sign-in. The one of a virtual machine keeps its own number of retries.
/// `transport`: only tests set it.
fn client_options(
    is_local: bool,
    transport: Option<Transport>,
) -> Result<ClientOptions, SecretError> {
    let own = || http(is_local).map(|client| Transport::new(Arc::new(client)));
    let retry = RetryOptions::exponential(ExponentialRetryOptions {
        max_retries: RETRIES,
        ..Default::default()
    });
    Ok(ClientOptions {
        retry,
        transport: Some(transport.map_or_else(own, Ok)?),
        ..Default::default()
    })
}

fn parameters(value: &[u8]) -> KeyOperationParameters {
    KeyOperationParameters {
        algorithm: Some(EncryptionAlgorithm::RsaOaep256),
        value: Some(value.to_vec()),
        ..Default::default()
    }
}

impl KeyVault {
    /// Proves the key with one wrap and one unwrap. The wrap tells the version.
    /// `transport`: only tests set it.
    pub(crate) async fn connect(
        key_url: &str,
        sign_in: SignIn,
        transport: Option<Transport>,
    ) -> Result<Self, SecretError> {
        let id = parse(key_url).ok_or_else(|| {
            refused("must be the address of a key, https://<vault>.vault.azure.net/keys/<name>")
        })?;
        let options = KeyClientOptions {
            client_options: client_options(false, transport)?,
            ..Default::default()
        };
        let check = sign_in.check;
        let client = KeyClient::new(&id.vault_url, sign_in.credential, Some(options));
        let mut vault = Self {
            client: client.map_err(|error| failed(&error, check))?,
            check,
            name: id.name,
            version: String::new(),
        };
        let proved = async {
            let data_key = Zeroizing::new(random()?);
            let (version, wrapped) = vault.wrap_with(id.version, &data_key).await?;
            vault.version = version;
            let same = vault.unwrap_with(&vault.version, &wrapped).await? == Some(data_key);
            same.then_some(()).ok_or(SecretError::Broken)
        };
        proved.await.map_err(|error| match error {
            SecretError::Unavailable => refused(&format!(
                "the key vault or the sign-in at Azure gave no usable answer, check the address, the \
                 network, the proxy and {check}"
            )),
            SecretError::Broken => refused(
                "this host does not give a key back as a key vault does, check the address",
            ),
            named @ SecretError::Config(_) => named,
        })?;
        Ok(vault)
    }

    async fn answer(
        &self,
        call: impl Future<Output = azure_core::Result<Response<KeyOperationResult>>>,
    ) -> Result<KeyOperationResult, SecretError> {
        let read = async { call.await?.into_model() };
        let Ok(result) = tokio::time::timeout(LIMIT, read).await else {
            tracing::warn!("Azure gave no usable answer within {LIMIT:?}");
            return Err(SecretError::Unavailable);
        };
        result.map_err(|error| failed(&error, self.check))
    }

    /// `None`: the newest version. The answer names the version that was used.
    async fn wrap_with(
        &self,
        key_version: Option<String>,
        data_key: &[u8; 32],
    ) -> Result<(String, Vec<u8>), SecretError> {
        let content = parameters(data_key).try_into();
        let content = content.map_err(|_| SecretError::Unavailable)?;
        let options = KeyClientWrapKeyOptions {
            key_version,
            ..Default::default()
        };
        let call = self.client.wrap_key(&self.name, content, Some(options));
        let wrapped = self.answer(call).await?;
        let version = wrapped.resource_id().ok().and_then(|id| id.version);
        let version = version.filter(|version| is_version(version));
        version.zip(wrapped.result).ok_or(SecretError::Unavailable)
    }

    /// `None`: the vault answered, but not with a data key.
    async fn unwrap_with(
        &self,
        key_id: &str,
        wrapped: &[u8],
    ) -> Result<Option<Zeroizing<[u8; 32]>>, SecretError> {
        self.knows(key_id)?;
        let content = parameters(wrapped).try_into();
        let content = content.map_err(|_| SecretError::Unavailable)?;
        let call = self.client.unwrap_key(&self.name, key_id, content, None);
        let data_key = self.answer(call).await?.result.map(Zeroizing::new);
        let data_key = data_key.and_then(|bytes| <[u8; 32]>::try_from(bytes.as_slice()).ok());
        Ok(data_key.map(Zeroizing::new))
    }
}

#[async_trait]
impl KeyWrapper for KeyVault {
    fn key_id(&self) -> &str {
        &self.version
    }

    fn is_remote(&self) -> bool {
        true
    }

    /// Every id in the form of a version counts as known: only the vault can say that it is gone.
    fn knows(&self, key_id: &str) -> Result<(), SecretError> {
        if is_version(key_id) {
            Ok(())
        } else if is_local_id(key_id) {
            Err(SecretError::Config(
                "secrets.mode: the stored passwords were locked by the local key, set it back to LocalKey"
                    .into(),
            ))
        } else {
            Err(SecretError::Broken)
        }
    }

    async fn wrap(&self, data_key: &[u8; 32]) -> Result<Vec<u8>, SecretError> {
        let (version, wrapped) = self.wrap_with(Some(self.version.clone()), data_key).await?;
        // The envelope names the pinned version. Under another one it would never open again.
        if version != self.version {
            return Err(SecretError::Unavailable);
        }
        Ok(wrapped)
    }

    async fn unwrap(
        &self,
        key_id: &str,
        wrapped: &[u8],
    ) -> Result<Zeroizing<[u8; 32]>, SecretError> {
        self.unwrap_with(key_id, wrapped)
            .await?
            .ok_or_else(does_not_open)
    }
}

/// Which way to sign in, from the environment. An empty value counts as not set.
/// `transport`: only tests set it.
pub(crate) fn credential(
    env: impl Fn(&str) -> Option<String>,
    transport: Option<Transport>,
) -> Result<SignIn, SecretError> {
    const FILE: &str = "AZURE_FEDERATED_TOKEN_FILE";
    const SECRET: &str = "AZURE_CLIENT_SECRET";
    const TENANT: &str = "AZURE_TENANT_ID";
    const CLIENT: &str = "AZURE_CLIENT_ID";
    let get = |name| env(name).filter(|value| !value.is_empty());
    let need = |name| get(name).ok_or_else(|| SecretError::Config(format!("{name}: is missing")));
    // The crate reads this one itself, and takes an empty one for an address.
    let host = || match env("AZURE_AUTHORITY_HOST") {
        Some(host) if !host.starts_with("https://") => Err(SecretError::Config(
            "AZURE_AUTHORITY_HOST: must begin with https://, or not be set at all".into(),
        )),
        _ => Ok(()),
    };
    // The error of the crate may hold the value.
    let wrong = |text: &'static str| move |_| SecretError::Config(text.into());
    if let Some(file) = get(FILE) {
        host()?;
        let options = WorkloadIdentityCredentialOptions {
            credential_options: ClientAssertionCredentialOptions {
                client_options: client_options(false, transport)?,
            },
            client_id: Some(need(CLIENT)?),
            tenant_id: Some(need(TENANT)?),
            token_file_path: Some(file.into()),
        };
        let made = WorkloadIdentityCredential::new(Some(options));
        return Ok(SignIn {
            name: "workload identity",
            check: "AZURE_TENANT_ID, AZURE_CLIENT_ID and the file in AZURE_FEDERATED_TOKEN_FILE",
            credential: made.map_err(wrong(
                "AZURE_FEDERATED_TOKEN_FILE or AZURE_TENANT_ID: cannot be used",
            ))?,
        });
    }
    if let Some(secret) = get(SECRET) {
        host()?;
        let (tenant, client) = (need(TENANT)?, need(CLIENT)?);
        let options = ClientSecretCredentialOptions {
            client_options: client_options(false, transport)?,
        };
        let made = ClientSecretCredential::new(&tenant, client, secret.into(), Some(options));
        return Ok(SignIn {
            name: "client secret",
            check: "AZURE_TENANT_ID, AZURE_CLIENT_ID and AZURE_CLIENT_SECRET",
            credential: made.map_err(wrong("AZURE_TENANT_ID: cannot be used"))?,
        });
    }
    let options = ManagedIdentityCredentialOptions {
        user_assigned_id: get(CLIENT).map(UserAssignedId::ClientId),
        client_options: client_options(true, transport)?,
    };
    let made = ManagedIdentityCredential::new(Some(options));
    Ok(SignIn {
        name: "managed identity",
        check: "the managed identity of this machine. Outside Azure set AZURE_TENANT_ID, \
                AZURE_CLIENT_ID and AZURE_CLIENT_SECRET",
        // For example Azure Arc.
        credential: made.map_err(wrong(
            "secrets.mode: the managed identity of this kind of machine is not supported. Set \
             AZURE_TENANT_ID, AZURE_CLIENT_ID and AZURE_CLIENT_SECRET",
        ))?,
    })
}

#[cfg(test)]
mod tests {
    use std::{
        io::Write,
        sync::{Mutex, MutexGuard},
    };

    use azure_core::{
        credentials::{AccessToken, TokenRequestOptions},
        http::{
            AsyncRawResponse, Body, HttpClient, Request, StatusCode,
            headers::{AUTHORIZATION, Headers, WWW_AUTHENTICATE},
        },
        json::from_json,
        time::OffsetDateTime,
    };
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    use emaigrator_core::TenantId;
    use secrecy::ExposeSecret;
    use tokio::time::{Instant, sleep};
    use tracing_subscriber::fmt::MakeWriter;
    use uuid::Uuid;

    use super::*;
    use crate::secrets::{open, seal};

    const KEY: &str = "https://test.vault.azure.net/keys/master";
    const FIRST: &str = "0123456789abcdef0123456789abcdef";
    const SECOND: &str = "fedcba9876543210fedcba9876543210";
    const TOKEN: &str = "canary-token";
    const ROW: Uuid = Uuid::from_u128(7);
    /// Its code has 61 characters.
    const LONG: &str =
        r#"{"error":{"code":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}}"#;

    /// What the vault does with a request that is signed in.
    #[derive(Clone, Debug, Default)]
    enum Mood {
        #[default]
        Well,
        Answers(u16),
        /// A status with a text of its own. 200: another text in place of the answer.
        Says(u16, &'static str),
        Silent,
        Unreachable(ErrorKind),
    }

    #[derive(Debug, Default)]
    struct World {
        has_second: bool,
        mood: Mood,
        /// Every request, also one without a token.
        asked: usize,
        /// Of the requests with a token.
        paths: Vec<String>,
        bodies: Vec<String>,
    }

    /// A key vault in this process. A wrap is an XOR with the byte of the version.
    #[derive(Debug, Default)]
    struct Vault(Mutex<World>);

    fn byte_of(version: &str) -> Option<u8> {
        match version {
            FIRST => Some(0x5a),
            SECOND => Some(0xa5),
            _ => None,
        }
    }

    impl Vault {
        fn world(&self) -> MutexGuard<'_, World> {
            self.0.lock().unwrap()
        }
        fn mood(&self, mood: Mood) {
            self.world().mood = mood;
        }
        fn calls(&self) -> usize {
            self.world().paths.len()
        }
        async fn connect(self: &Arc<Self>, key_url: &str) -> Result<KeyVault, SecretError> {
            let transport = Transport::new(self.clone());
            KeyVault::connect(key_url, sign_in(None), Some(transport)).await
        }
    }

    fn answer(status: u16, body: String) -> AsyncRawResponse {
        AsyncRawResponse::from_bytes(StatusCode::from(status), Headers::new(), body)
    }

    #[async_trait]
    impl HttpClient for Vault {
        async fn execute_request(&self, request: &Request) -> azure_core::Result<AsyncRawResponse> {
            self.world().asked += 1;
            let token = request.headers().get_optional_str(&AUTHORIZATION);
            if token != Some(&format!("Bearer {TOKEN}")) {
                let mut headers = Headers::new();
                headers.insert(
                    WWW_AUTHENTICATE,
                    "Bearer authorization=\"https://login.microsoftonline.com/t\", resource=\"https://vault.azure.net\"",
                );
                return Ok(AsyncRawResponse::from_bytes(
                    StatusCode::Unauthorized,
                    headers,
                    "",
                ));
            }
            let Body::Bytes(body) = request.body() else {
                panic!("a stream as body");
            };
            let path = request.url().path().to_owned();
            let (mood, newest) = {
                let mut world = self.world();
                world.paths.push(path.clone());
                world.bodies.push(String::from_utf8(body.to_vec()).unwrap());
                let newest = if world.has_second { SECOND } else { FIRST };
                (world.mood.clone(), newest)
            };
            match mood {
                Mood::Well => {}
                Mood::Answers(status) => {
                    // The service names the vault and the caller in its texts.
                    let text = "Caller canary-client at test.vault.azure.net/keys/master";
                    // The first one is the example of the documentation.
                    let code = match status {
                        400 => "BadArgument",
                        403 => "Forbidden",
                        _ => "KeyNotFound",
                    };
                    let body = format!(r#"{{"error":{{"code":"{code}","message":"{text}"}}}}"#);
                    return Ok(answer(status, body));
                }
                Mood::Says(status, text) => return Ok(answer(status, text.into())),
                Mood::Silent => sleep(Duration::from_hours(1)).await,
                Mood::Unreachable(kind) => {
                    let text = "no route to test.vault.azure.net";
                    return Err(azure_core::Error::with_message(kind, text));
                }
            }
            let parts: Vec<_> = path.split('/').filter(|part| !part.is_empty()).collect();
            let version = match parts[..] {
                ["keys", "master", "wrapkey"] => newest,
                ["keys", "master", version, "wrapkey" | "unwrapkey"] => version,
                _ => panic!("{path}"),
            };
            let Some(byte) = byte_of(version) else {
                return Ok(answer(404, String::new()));
            };
            let asked: KeyOperationParameters = from_json(body)?;
            let value: Vec<u8> = asked.value.unwrap().iter().map(|b| b ^ byte).collect();
            let value = URL_SAFE_NO_PAD.encode(value);
            let body = format!(r#"{{"kid":"{KEY}/{version}","value":"{value}"}}"#);
            Ok(answer(200, body))
        }
    }

    /// Asks nobody. `Some`: the sign-in fails like this.
    #[derive(Debug)]
    struct Token(Option<ErrorKind>);

    fn sign_in(fault: Option<ErrorKind>) -> SignIn {
        SignIn {
            name: "test",
            check: "the AZURE_ variables",
            credential: Arc::new(Token(fault)),
        }
    }

    #[async_trait]
    impl TokenCredential for Token {
        async fn get_token(
            &self,
            _: &[&str],
            _: Option<TokenRequestOptions<'_>>,
        ) -> azure_core::Result<AccessToken> {
            if let Some(kind) = &self.0 {
                // As the real ones do it: the cause is inside, and the text names the client.
                let cause = azure_core::Error::with_message(kind.clone(), "canary-client");
                return Err(azure_core::Error::new(ErrorKind::Credential, cause));
            }
            Ok(AccessToken::new(
                TOKEN,
                OffsetDateTime::now_utc() + Duration::from_hours(1),
            ))
        }
    }

    fn tenant() -> TenantId {
        TenantId::new(Uuid::from_u128(1)).unwrap()
    }

    async fn sealed(keys: &KeyVault, text: &str) -> Vec<u8> {
        seal(keys, tenant(), ROW, &text.into()).await.unwrap()
    }

    async fn opened(keys: &KeyVault, sealed: &[u8]) -> Result<String, SecretError> {
        let secret = open(keys, tenant(), ROW, sealed).await?;
        Ok(secret.expose_secret().to_owned())
    }

    /// No text of an error names the key, the vault, the client or the token.
    fn is_clean(text: &str) -> bool {
        let known = ["test.vault", "master", "canary", "microsoftonline"];
        !known.iter().any(|word| text.contains(word))
    }

    /// The text of a refused start.
    fn refused(started: Result<KeyVault, SecretError>) -> String {
        let Err(SecretError::Config(text)) = started else {
            panic!("no Config error");
        };
        assert!(text.contains("secrets.key_url"), "{text}");
        assert!(is_clean(&text), "{text}");
        text
    }

    #[tokio::test]
    async fn g49_key_vault_mode_starts_after_a_wrap_and_unwrap() {
        let vault = Arc::new(Vault::default());
        let keys = vault.connect(KEY).await.unwrap();
        assert_eq!(keys.key_id(), FIRST);
        // `/health` asks nobody on the network.
        assert!(keys.is_remote());
        {
            let world = vault.world();
            let [wrap, unwrap] = &world.paths[..] else {
                panic!("{:?}", world.paths);
            };
            // No version: the vault takes the newest.
            assert_eq!(wrap, "/keys/master//wrapkey");
            assert!(unwrap.ends_with(&format!("/{FIRST}/unwrapkey")), "{unwrap}");
        }
        let envelope = sealed(&keys, "p@ss word").await;
        assert_eq!(opened(&keys, &envelope).await.unwrap(), "p@ss word");
        let world = vault.world();
        assert_eq!(world.bodies.len(), 4);
        for body in &world.bodies {
            assert!(body.contains(r#""alg":"RSA-OAEP-256""#), "{body}");
        }
    }

    #[tokio::test]
    async fn g49_rotation_at_the_vault_opens_old_and_new_envelopes() {
        let vault = Arc::new(Vault::default());
        let before = vault.connect(KEY).await.unwrap();
        let a = sealed(&before, "a").await;
        vault.world().has_second = true;
        // Pinned: a rotation during a run changes nothing until the next start.
        let b = sealed(&before, "b").await;
        assert!(b[2..].starts_with(FIRST.as_bytes()));

        let after = vault.connect(KEY).await.unwrap();
        assert_eq!(after.key_id(), SECOND);
        assert_eq!(opened(&after, &a).await.unwrap(), "a");
        let last = vault.world().paths.last().unwrap().clone();
        assert!(last.ends_with(&format!("/{FIRST}/unwrapkey")), "{last}");
        assert_eq!(opened(&after, &b).await.unwrap(), "b");
        let c = sealed(&after, "c").await;
        assert!(c[2..].starts_with(SECOND.as_bytes()));
        assert_eq!(opened(&after, &c).await.unwrap(), "c");

        // A version in the address is the pinned one.
        let pinned = vault.connect(&format!("{KEY}/{FIRST}")).await.unwrap();
        assert_eq!(pinned.key_id(), FIRST);

        // The envelope of a local key: the mode was changed, and can be changed back.
        let calls = vault.calls();
        let local = after.unwrap("00112233aabbccdd", &[0; 60]).await;
        let Err(SecretError::Config(text)) = local else {
            panic!("no Config error");
        };
        assert!(text.starts_with("secrets.mode: "), "{text}");
        // No key id at all.
        for id in [
            "",
            "../../secrets/x",
            "g0112233aabbccdd",
            &"g".repeat(32),
            &FIRST[1..],
        ] {
            let damaged = after.unwrap(id, &[0; 60]).await;
            assert_eq!(damaged.unwrap_err(), SecretError::Broken, "{id}");
        }
        assert_eq!(vault.calls(), calls);
    }

    #[tokio::test]
    async fn g49_vault_refusal_stops_the_start() {
        let vault = Arc::new(Vault::default());
        vault.mood(Mood::Answers(403));
        let text = refused(vault.connect(KEY).await);
        assert!(text.contains("Key Vault Crypto Service Encryption User"));
        // A managed HSM has no such role.
        assert!(text.contains("the right to wrap and unwrap"), "{text}");
        assert!(text.contains("network"), "{text}");
        vault.mood(Mood::Answers(404));
        let text = refused(vault.connect(KEY).await);
        assert!(text.contains("not there"), "{text}");
        // An EC key, or one that is too short.
        vault.mood(Mood::Answers(400));
        let text = refused(vault.connect(KEY).await);
        assert!(text.contains("RSA"), "{text}");
        // 32 bytes come back, but not the ones that went in.
        let other = r#"{"kid":"https://test.vault.azure.net/keys/master/0123456789abcdef0123456789abcdef","value":"AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8"}"#;
        // Something else that answers 200.
        for says in [other, "{}", "<html>welcome</html>"] {
            vault.mood(Mood::Says(200, says));
            let text = refused(vault.connect(KEY).await);
            assert!(text.contains("check the address"), "{text}");
            assert!(!text.contains("RSA"), "{text}");
        }

        let vault = Arc::new(Vault::default());
        for wrong in [
            "",
            "not-an-address",
            "http://test.vault.azure.net/keys/master",
            "https://test.vault.azure.net/secrets/x",
            "https://test.vault.azure.net/keys",
            "https://test.vault.azure.net/keys/master/version",
            "https://test.vault.azure.net/keys/master/0123456789abcdef0123456789abcdef/x",
            "https://test.vault.azure.net/keys/master?x=1",
            "https://me@test.vault.azure.net/keys/master",
            "https://me:pw@test.vault.azure.net/keys/master",
        ] {
            let text = refused(vault.connect(wrong).await);
            assert!(text.contains("must be the address of a key"), "{text}");
        }
        assert_eq!(vault.world().asked, 0);
        // The client itself refuses these: their answer names another service, so no token goes there.
        for wrong in [
            "https://vault.example.com/keys/master",
            "https://test.vault.azure.net./keys/master",
            "https://testvault.azure.net/keys/master",
        ] {
            let text = refused(vault.connect(wrong).await);
            assert!(text.contains("this host is no key vault"), "{text}");
        }
        assert_eq!(vault.calls(), 0);
        let port = "https://test.vault.azure.net:8443/keys/master/";
        assert!(vault.connect(port).await.is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn g49_vault_outage_is_unavailable_not_broken() {
        let vault = Arc::new(Vault::default());
        let keys = vault.connect(KEY).await.unwrap();
        let envelope = sealed(&keys, "a").await;
        for mood in [
            Mood::Answers(503),
            Mood::Answers(504),
            Mood::Answers(500),
            Mood::Answers(429),
            Mood::Answers(408),
            // Something on the way, which knows nothing about a role.
            Mood::Answers(302),
            Mood::Answers(407),
            Mood::Says(200, "<html>a proxy</html>"),
            Mood::Says(200, "{}"),
            Mood::Silent,
            Mood::Unreachable(ErrorKind::Connection),
            Mood::Unreachable(ErrorKind::Io),
        ] {
            vault.mood(mood.clone());
            let is_silent = matches!(mood, Mood::Silent);
            let (since, calls) = (Instant::now(), vault.calls());
            let result = opened(&keys, &envelope).await;
            let is_empty = matches!(mood, Mood::Says(200, "{}"));
            let error = if is_empty {
                Err(does_not_open())
            } else {
                Err(SecretError::Unavailable)
            };
            assert_eq!(result, error, "{mood:?}");
            assert!(since.elapsed().as_secs() <= 10, "{mood:?}");
            // The whole limit is used, and three times it is tried again. An answer that cannot be read
            // is one.
            assert_eq!(since.elapsed().as_secs() == 10, is_silent, "{mood:?}");
            let is_answer = matches!(mood, Mood::Says(..) | Mood::Answers(302 | 407));
            let times = if is_silent || is_answer { 1 } else { 4 };
            assert_eq!(vault.calls() - calls, times, "{mood:?}");
            let since = Instant::now();
            let sealed = seal(&keys, tenant(), ROW, &"b".into()).await;
            assert_eq!(sealed, Err(SecretError::Unavailable), "{mood:?}");
            assert!(since.elapsed().as_secs() <= 10, "{mood:?}");
            // The start says it with the name of the setting.
            let since = Instant::now();
            let text = refused(vault.connect(KEY).await);
            assert!(text.contains("the network, the proxy and "), "{text}");
            assert!(since.elapsed().as_secs() <= 20, "{mood:?}");
        }
        vault.mood(Mood::Well);
        assert_eq!(opened(&keys, &envelope).await.unwrap(), "a");
    }

    #[tokio::test]
    async fn a_refused_unwrap_is_no_broken_secret() {
        let vault = Arc::new(Vault::default());
        let keys = vault.connect(KEY).await.unwrap();
        let envelope = sealed(&keys, "a").await;
        // The version was disabled or deleted, or the role was taken away. A 400 can come from a proxy
        // or a gateway too, so also that one is no end.
        for (mood, word) in [
            (Mood::Answers(401), "tenant"),
            (Mood::Answers(403), "version"),
            (Mood::Answers(404), "version"),
            (Mood::Answers(400), "RSA"),
            (Mood::Says(400, "<html>a proxy</html>"), "RSA"),
            (Mood::Says(400, ""), "RSA"),
            (Mood::Says(400, "{}"), "RSA"),
        ] {
            vault.mood(mood.clone());
            let error = opened(&keys, &envelope).await.unwrap_err();
            let SecretError::Config(text) = &error else {
                panic!("{mood:?}: {error:?}");
            };
            assert!(text.contains(word), "{text}");
            assert!(is_clean(&format!("{error} {error:?}")), "{text}");
        }
        // 3 bytes in place of a data key: no answer of a vault.
        vault.mood(Mood::Says(200, r#"{"value":"AAEC"}"#));
        let error = opened(&keys, &envelope).await;
        assert_eq!(error, Err(does_not_open()));
        // The start has no stored password yet.
        vault.mood(Mood::Says(
            200,
            r#"{"kid":"https://test.vault.azure.net/keys/master/0123456789abcdef0123456789abcdef","value":"AAEC"}"#,
        ));
        let text = refused(vault.connect(KEY).await);
        assert!(text.contains("does not give a key back"), "{text}");
        // Sealed under another version than the envelope would name.
        vault.mood(Mood::Says(
            200,
            r#"{"kid":"https://test.vault.azure.net/keys/master/fedcba9876543210fedcba9876543210","value":"AAEC"}"#,
        ));
        let sealed = seal(&keys, tenant(), ROW, &"b".into()).await;
        assert_eq!(sealed, Err(SecretError::Unavailable));
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_sign_in_stops_the_start_and_names_no_client() {
        let refusal = |status| ErrorKind::HttpResponse {
            status,
            error_code: Some("7000215".into()),
            raw_response: None,
        };
        for (kind, word) in [
            (refusal(StatusCode::Unauthorized), "refused the sign-in"),
            // As Microsoft Entra answers to a tenant that is not there.
            (refusal(StatusCode::BadRequest), "refused the sign-in"),
            (ErrorKind::Other, "refused the sign-in"),
            (ErrorKind::Connection, "network"),
            // Not Entra: a page in between, and a proxy that wants a password.
            (refusal(StatusCode::Found), "network"),
            (refusal(StatusCode::ProxyAuthenticationRequired), "network"),
        ] {
            let vault = Arc::new(Vault::default());
            let transport = Some(Transport::new(vault.clone()));
            let text = refused(KeyVault::connect(KEY, sign_in(Some(kind)), transport).await);
            assert!(text.contains(word), "{text}");
            assert!(text.contains("the AZURE_ variables"), "{text}");
            assert_eq!(vault.calls(), 0);
        }
    }

    #[test]
    fn ops_new_20_credential_follows_the_variables() {
        let sign_in = |set: &[(&str, &str)]| {
            let found = credential(
                |name| {
                    let value = set.iter().find(|(key, _)| *key == name);
                    value.map(|(_, value)| (*value).to_owned())
                },
                None,
            );
            // Every variable that a text names is set, or has to be.
            found.map(|found| {
                let outside = found.check.contains("Outside Azure set AZURE_TENANT_ID");
                assert_eq!(outside, found.name == "managed identity");
                found.name
            })
        };
        let tenant = ("AZURE_TENANT_ID", "11111111-1111-4111-8111-111111111111");
        let client = ("AZURE_CLIENT_ID", "22222222-2222-4222-8222-222222222222");
        let secret = ("AZURE_CLIENT_SECRET", "canary-secret");
        let file = ("AZURE_FEDERATED_TOKEN_FILE", "Cargo.toml");
        let no_file = ("AZURE_FEDERATED_TOKEN_FILE", "");
        let no_host = ("AZURE_AUTHORITY_HOST", "");
        for (set, name) in [
            (&[file, tenant, client, secret][..], "workload identity"),
            (&[no_file, tenant, client, secret], "client secret"),
            (&[tenant, client, secret], "client secret"),
            (&[client], "managed identity"),
            (&[tenant, client], "managed identity"),
            // Only the other two ask that host.
            (&[no_host], "managed identity"),
            (&[], "managed identity"),
        ] {
            assert_eq!(sign_in(set), Ok(name));
        }
        for (set, missing) in [
            (&[client, secret][..], "AZURE_TENANT_ID"),
            (&[tenant, secret], "AZURE_CLIENT_ID"),
            (
                &[tenant, secret, ("AZURE_CLIENT_ID", "")],
                "AZURE_CLIENT_ID",
            ),
            (&[no_host, tenant, client, secret], "AZURE_AUTHORITY_HOST"),
            (&[no_host, file, tenant, client], "AZURE_AUTHORITY_HOST"),
            (
                &[tenant, client, secret, ("AZURE_AUTHORITY_HOST", "http://a")],
                "AZURE_AUTHORITY_HOST",
            ),
            (&[file, client], "AZURE_TENANT_ID"),
            (&[file, tenant], "AZURE_CLIENT_ID"),
            (
                &[("AZURE_FEDERATED_TOKEN_FILE", "/none"), tenant, client],
                "AZURE_FEDERATED_TOKEN_FILE",
            ),
            (
                &[client, secret, ("AZURE_TENANT_ID", "a b")],
                "AZURE_TENANT_ID",
            ),
        ] {
            let Err(SecretError::Config(text)) = sign_in(set) else {
                panic!("{missing}");
            };
            assert!(text.contains(missing), "{text}");
            for (_, value) in set {
                assert!(value.is_empty() || !text.contains(value), "{text}");
            }
        }
    }

    /// Microsoft Entra or the metadata address. Answers with this status, and with a token for 200.
    #[derive(Debug)]
    struct Entra(u16, Mutex<Vec<String>>);

    #[async_trait]
    impl HttpClient for Entra {
        async fn execute_request(&self, request: &Request) -> azure_core::Result<AsyncRawResponse> {
            self.1.lock().unwrap().push(request.url().to_string());
            let body = if self.0 == 200 {
                r#"{"token_type":"Bearer","access_token":"canary-token","expires_in":3599,"expires_on":"4102444800","resource":"x"}"#
            } else {
                r#"{"error":"invalid_client","error_description":"canary","error_codes":[7000215]}"#
            };
            Ok(answer(self.0, body.into()))
        }
    }

    /// The real sign-ins, up to the network.
    #[tokio::test(start_paused = true)]
    async fn each_sign_in_gets_a_token_and_is_tried_four_times() {
        let client = [("AZURE_TENANT_ID", "t"), ("AZURE_CLIENT_ID", "c")];
        let secret = [&client[..], &[("AZURE_CLIENT_SECRET", "s")]].concat();
        let file = [&client[..], &[("AZURE_FEDERATED_TOKEN_FILE", "Cargo.toml")]].concat();
        let entra = "https://login.microsoftonline.com/t/oauth2/v2.0/token";
        let metadata = "http://169.254.169.254/metadata/identity/oauth2/token?";
        // The crate has its own number for the metadata address, and nobody can change it.
        for (set, address, times) in [
            (&secret[..], entra, 4),
            (&file, entra, 4),
            (&[], metadata, 7),
        ] {
            for (status, asked) in [(200, 1), (400, 1), (503, times)] {
                let service = Arc::new(Entra(status, Mutex::default()));
                let env = |name: &str| {
                    let value = set.iter().find(|(key, _)| *key == name);
                    value.map(|(_, value)| (*value).to_owned())
                };
                let sign_in = credential(env, Some(Transport::new(service.clone()))).unwrap();
                let scope = ["https://vault.azure.net/.default"];
                let token = sign_in.credential.get_token(&scope, None).await;
                assert_eq!(token.is_ok(), status == 200, "{address} {status}");
                let requests = service.1.lock().unwrap();
                assert_eq!(requests.len(), asked, "{address} {status}");
                assert!(requests[0].starts_with(address), "{requests:?}");
                if let Err(error) = token {
                    let found = failed(&error, sign_in.check);
                    let is_away = found == SecretError::Unavailable;
                    assert_eq!(is_away, status == 503, "{found:?}");
                }
            }
        }
    }

    /// The machine answers there itself. A proxy could only be wrong.
    #[test]
    fn the_metadata_address_is_asked_without_a_proxy() {
        let settings = |is_local| format!("{:?}", http(is_local).unwrap());
        assert!(settings(false).contains("proxies"));
        assert!(!settings(true).contains("proxies"));
        for is_local in [false, true] {
            let client = settings(is_local);
            assert!(client.contains("Policy(None)"), "{client}");
        }
    }

    /// The part in the child process of the next test.
    async fn asks_all_three() {
        let scope = ["https://vault.azure.net/.default"];
        let sign_in = credential(|_| None, None).unwrap();
        sign_in.credential.get_token(&scope, None).await.unwrap();
        // Nobody listens at the ports 1 and 2, with a proxy and without.
        let env = |name: &str| std::env::var(name).ok();
        let secret = credential(env, None).unwrap();
        assert!(secret.credential.get_token(&scope, None).await.is_err());
        let vault = KeyVault::connect("https://127.0.0.1:2/keys/master", sign_in, None).await;
        assert!(vault.is_err());
    }

    /// In a process of its own, because only the environment says where the metadata are and which
    /// proxy there is.
    #[tokio::test]
    async fn only_the_managed_identity_passes_the_proxy_by() {
        const NAME: &str = "keyvault::tests::only_the_managed_identity_passes_the_proxy_by";
        // A name of our own: a machine in Azure sets `IDENTITY_ENDPOINT` itself.
        const CHILD: &str = "EMAIGRATOR_PROXY_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            return asks_all_three().await;
        }
        // Gives this answer to everybody and notes the first line of each request.
        let listen = |answer: String| {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let address = format!("http://{}", listener.local_addr().unwrap());
            let lines = Arc::new(Mutex::new(vec![]));
            let noted = lines.clone();
            std::thread::spawn(move || {
                for asked in listener.incoming() {
                    let mut asked = asked.unwrap();
                    let mut request = [0; 4096];
                    let length = std::io::Read::read(&mut asked, &mut request).unwrap_or(0);
                    let text = String::from_utf8_lossy(&request[..length]).into_owned();
                    let line = text.lines().next().unwrap_or_default().to_owned();
                    noted.lock().unwrap().push(line);
                    _ = asked.write_all(answer.as_bytes());
                }
            });
            (address, lines)
        };
        let token = r#"{"token_type":"Bearer","access_token":"t","expires_on":"4102444800","resource":"x"}"#;
        let length = token.len();
        let head = "connection: close\r\ncontent-length:";
        let (metadata, asked) =
            listen(format!("HTTP/1.1 200 OK\r\n{head} {length}\r\n\r\n{token}"));
        let (proxy, passed) = listen(format!("HTTP/1.1 502 Bad Gateway\r\n{head} 0\r\n\r\n"));
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        let child = child.args(["--exact", NAME]).env_clear().envs([
            (CHILD, "1".to_owned()),
            ("IDENTITY_ENDPOINT", format!("{metadata}/token")),
            ("IDENTITY_HEADER", "x".to_owned()),
            ("AZURE_AUTHORITY_HOST", "https://127.0.0.1:1".to_owned()),
            ("AZURE_TENANT_ID", "x".to_owned()),
            ("AZURE_CLIENT_ID", "x".to_owned()),
            ("AZURE_CLIENT_SECRET", "x".to_owned()),
            ("HTTP_PROXY", proxy.clone()),
            ("HTTPS_PROXY", proxy),
        ]);
        let ended = child.output().unwrap();
        let text = String::from_utf8_lossy(&ended.stdout);
        assert!(ended.status.success(), "{text}");
        assert_eq!(asked.lock().unwrap().len(), 1);
        let mut passed = passed.lock().unwrap().clone();
        passed.dedup();
        assert_eq!(
            passed,
            [
                "CONNECT 127.0.0.1:1 HTTP/1.1",
                "CONNECT 127.0.0.1:2 HTTP/1.1"
            ]
        );
    }

    #[derive(Clone, Default)]
    struct Lines(Arc<Mutex<Vec<u8>>>);

    impl Write for Lines {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().write(bytes)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl MakeWriter<'_> for Lines {
        type Writer = Self;
        fn make_writer(&self) -> Self {
            self.clone()
        }
    }

    /// The program writes its own lines, and of other crates only warnings and errors.
    #[tokio::test(start_paused = true)]
    async fn no_line_that_the_program_writes_names_the_vault_or_the_client() {
        let lines = Lines::default();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(lines.clone())
            .finish();
        let guard = tracing::subscriber::set_default(subscriber);
        // Another test may have asked first, without a subscriber.
        tracing::callsite::rebuild_interest_cache();
        let client = "22222222-2222-4222-8222-222222222222";
        let env = |name: &str| (name == "AZURE_CLIENT_ID").then(|| client.to_owned());
        credential(env, None).unwrap();
        let vault = Arc::new(Vault::default());
        let keys = vault.connect(KEY).await.unwrap();
        let envelope = sealed(&keys, "canary-password").await;
        opened(&keys, &envelope).await.unwrap();
        for mood in [
            Mood::Answers(403),
            Mood::Answers(503),
            Mood::Says(200, "canary"),
            // A code that is a text.
            Mood::Says(403, r#"{"error":{"code":"canary at test.vault"}}"#),
            Mood::Says(403, LONG),
            Mood::Unreachable(ErrorKind::Connection),
            Mood::Silent,
        ] {
            vault.mood(mood);
            opened(&keys, &envelope).await.unwrap_err();
        }
        drop(guard);

        let text = String::from_utf8(lines.0.lock().unwrap().clone()).unwrap();
        // The user-assigned identity reaches the sign-in. Its crate says so in a line that nobody gets.
        assert!(text.contains(client), "{text}");
        let written = |line: &&str| {
            let mut words = line.split_whitespace().skip(1);
            let level = words.next().unwrap_or_default();
            matches!(level, "WARN" | "ERROR") || line.contains(" emaigrator")
        };
        let written: Vec<_> = text.lines().filter(written).collect();
        assert!(written.len() >= 7, "{written:?}");
        let has = |text: &str| written.iter().any(|line| line.contains(text));
        assert!(has("failed: Forbidden"), "{written:?}");
        assert!(has("failed: an answer without a code"), "{written:?}");
        // It can have answered, only not with a key.
        assert!(has("no usable answer within 10s"), "{written:?}");
        assert!(!has("canary") && !has("aaaaaaaa"), "{written:?}");
        for line in written {
            assert!(is_clean(line) && !line.contains(client), "{line}");
        }
        // Nothing at all holds what a token or a password opens.
        assert!(!text.contains("canary-password"));
        assert!(!text.contains(TOKEN), "{text}");
    }
}
