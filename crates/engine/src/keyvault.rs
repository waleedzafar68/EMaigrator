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
    ClientSecretCredential, ManagedIdentityCredential, ManagedIdentityCredentialOptions,
    UserAssignedId, WorkloadIdentityCredential, WorkloadIdentityCredentialOptions,
};
use azure_security_keyvault_keys::{
    KeyClient, KeyClientOptions, ResourceExt as _, ResourceId,
    models::{
        EncryptionAlgorithm, KeyClientWrapKeyOptions, KeyOperationParameters, KeyOperationResult,
    },
};
use zeroize::Zeroizing;

use crate::secrets::{KeyWrapper, SecretError, random};

/// For one wrap or unwrap with its sign-in and its retries. A start needs two.
const LIMIT: Duration = Duration::from_secs(10);
const RETRIES: u32 = 3;

pub(crate) struct KeyVault {
    client: KeyClient,
    name: String,
    /// The key id. Pinned: a rotation at the vault counts from the next start.
    version: String,
}

fn refused(problem: &str) -> SecretError {
    SecretError::Config(format!("secrets.key_url: {problem}"))
}

/// Azure: 32 characters. Such an id also goes into a path, so nothing else may pass.
fn is_version(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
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

/// `Broken` only when the vault itself says that it cannot use these bytes: the runner gives up a
/// mailbox for it. The texts of the crates name the vault and the client, so none is passed on.
fn failed(error: &azure_core::Error) -> SecretError {
    let mut cause = error;
    let signs_in = matches!(error.kind(), ErrorKind::Credential);
    while matches!(cause.kind(), ErrorKind::Credential)
        && let Some(inner) = cause.downcast_ref()
    {
        cause = inner;
    }
    let status = cause.http_status().map(u16::from);
    let what = if signs_in { "sign-in" } else { "key vault" };
    tracing::warn!(status, "the {what} of Azure failed: {}", cause.kind());
    match (cause.kind(), status) {
        (ErrorKind::Connection | ErrorKind::Io, _) | (_, Some(408 | 429 | 500..)) => {
            SecretError::Unavailable
        }
        _ if signs_in => refused(
            "Azure refused the sign-in of this program, check the AZURE_ variables or the managed identity",
        ),
        // An answer of something else, such as a proxy.
        (ErrorKind::DataConversion, _) => SecretError::Unavailable,
        (_, Some(400)) => SecretError::Broken,
        (_, Some(404)) => refused("this key, or this version of it, is not there"),
        _ => refused(
            "the key vault refused the request. The sign-in needs the role Key Vault Crypto Service \
             Encryption User, the network rules of the vault must let this program in, and the \
             version of the key must be enabled and not expired",
        ),
    }
}

async fn answer(
    call: impl Future<Output = azure_core::Result<Response<KeyOperationResult>>>,
) -> Result<KeyOperationResult, SecretError> {
    let read = async { call.await?.into_model() };
    let Ok(result) = tokio::time::timeout(LIMIT, read).await else {
        tracing::warn!("Azure gave no answer within {LIMIT:?}");
        return Err(SecretError::Unavailable);
    };
    result.map_err(|error| failed(&error))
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
        credential: Arc<dyn TokenCredential>,
        transport: Option<Transport>,
    ) -> Result<Self, SecretError> {
        let id = parse(key_url).ok_or_else(|| {
            refused("must be the address of a key, https://<vault>.vault.azure.net/keys/<name>")
        })?;
        let retry = RetryOptions::exponential(ExponentialRetryOptions {
            max_retries: RETRIES,
            ..Default::default()
        });
        let options = KeyClientOptions {
            client_options: ClientOptions {
                retry,
                transport,
                ..Default::default()
            },
            ..Default::default()
        };
        let client = KeyClient::new(&id.vault_url, credential, Some(options));
        let mut vault = Self {
            client: client.map_err(|error| failed(&error))?,
            name: id.name,
            version: String::new(),
        };
        let proved = async {
            let data_key = Zeroizing::new(random()?);
            let (version, wrapped) = vault.wrap_with(id.version, &data_key).await?;
            vault.version = version;
            let same = *vault.unwrap(&vault.version, &wrapped).await? == *data_key;
            same.then_some(()).ok_or(SecretError::Broken)
        };
        proved.await.map_err(|error| match error {
            SecretError::Unavailable => refused(
                "the key vault or the sign-in at Azure gave no usable answer, check the network",
            ),
            SecretError::Broken => refused(
                "this key cannot wrap with RSA-OAEP-256, use an RSA key of 2048 bits or more",
            ),
            named @ SecretError::Config(_) => named,
        })?;
        Ok(vault)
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
        let wrapped = answer(self.client.wrap_key(&self.name, content, Some(options))).await?;
        let version = wrapped.resource_id().ok().and_then(|id| id.version);
        version.zip(wrapped.result).ok_or(SecretError::Unavailable)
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
        // The envelope of a local key. The vault is not asked.
        if !is_version(key_id) {
            return Err(SecretError::Broken);
        }
        let content = parameters(wrapped).try_into();
        let content = content.map_err(|_| SecretError::Unavailable)?;
        let call = self.client.unwrap_key(&self.name, key_id, content, None);
        let data_key = answer(call).await?.result.ok_or(SecretError::Unavailable)?;
        let data_key = Zeroizing::new(data_key);
        <[u8; 32]>::try_from(data_key.as_slice())
            .map(Zeroizing::new)
            .map_err(|_| SecretError::Broken)
    }
}

/// Which way to sign in, from the environment. An empty value counts as not set.
pub(crate) fn credential(
    env: impl Fn(&str) -> Option<String>,
) -> Result<(&'static str, Arc<dyn TokenCredential>), SecretError> {
    const FILE: &str = "AZURE_FEDERATED_TOKEN_FILE";
    const SECRET: &str = "AZURE_CLIENT_SECRET";
    const TENANT: &str = "AZURE_TENANT_ID";
    const CLIENT: &str = "AZURE_CLIENT_ID";
    let get = |name| env(name).filter(|value| !value.is_empty());
    let need = |name| get(name).ok_or_else(|| SecretError::Config(format!("{name}: is missing")));
    // The error of the crate may hold the value.
    let wrong = |names| move |_| SecretError::Config(format!("{names}: cannot be used"));
    if let Some(file) = get(FILE) {
        let options = WorkloadIdentityCredentialOptions {
            client_id: Some(need(CLIENT)?),
            tenant_id: Some(need(TENANT)?),
            token_file_path: Some(file.into()),
            ..Default::default()
        };
        let made = WorkloadIdentityCredential::new(Some(options));
        let made = made.map_err(wrong("AZURE_FEDERATED_TOKEN_FILE or AZURE_TENANT_ID"))?;
        return Ok(("workload identity", made));
    }
    if let Some(secret) = get(SECRET) {
        let (tenant, client) = (need(TENANT)?, need(CLIENT)?);
        let made = ClientSecretCredential::new(&tenant, client, secret.into(), None);
        return Ok(("client secret", made.map_err(wrong(TENANT))?));
    }
    let options = ManagedIdentityCredentialOptions {
        user_assigned_id: get(CLIENT).map(UserAssignedId::ClientId),
        ..Default::default()
    };
    let made = ManagedIdentityCredential::new(Some(options)).map_err(wrong(CLIENT))?;
    Ok(("managed identity", made))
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

    /// What the vault does with a request that is signed in.
    #[derive(Clone, Debug, Default)]
    enum Mood {
        #[default]
        Well,
        Answers(u16),
        /// Another text in place of the answer.
        Says(&'static str),
        Silent,
        Unreachable,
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
            KeyVault::connect(key_url, Arc::new(SignIn(None)), Some(transport)).await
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
                    let body = format!(r#"{{"error":{{"code":"Refused","message":"{text}"}}}}"#);
                    return Ok(answer(status, body));
                }
                Mood::Says(text) => return Ok(answer(200, text.into())),
                Mood::Silent => sleep(Duration::from_hours(1)).await,
                Mood::Unreachable => {
                    let text = "no route to test.vault.azure.net";
                    return Err(azure_core::Error::with_message(ErrorKind::Connection, text));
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
    struct SignIn(Option<ErrorKind>);

    #[async_trait]
    impl TokenCredential for SignIn {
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

        // The envelope of a local key.
        let calls = vault.calls();
        let local = after.unwrap("00112233aabbccdd", &[0; 60]).await;
        assert_eq!(local.unwrap_err(), SecretError::Broken);
        assert_eq!(vault.calls(), calls);
    }

    #[tokio::test]
    async fn g49_vault_refusal_stops_the_start() {
        let vault = Arc::new(Vault::default());
        vault.mood(Mood::Answers(403));
        let text = refused(vault.connect(KEY).await);
        assert!(text.contains("Key Vault Crypto Service Encryption User"));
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
        vault.mood(Mood::Says(other));
        refused(vault.connect(KEY).await);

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
            refused(vault.connect(wrong).await);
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
            Mood::Answers(500),
            Mood::Answers(429),
            Mood::Answers(408),
            Mood::Says("<html>a proxy</html>"),
            Mood::Says("{}"),
            Mood::Silent,
            Mood::Unreachable,
        ] {
            vault.mood(mood.clone());
            let (since, calls) = (Instant::now(), vault.calls());
            let result = opened(&keys, &envelope).await;
            assert_eq!(result, Err(SecretError::Unavailable), "{mood:?}");
            assert!(since.elapsed().as_secs() <= 10, "{mood:?}");
            assert!(vault.calls() - calls <= 4, "{mood:?}");
            let since = Instant::now();
            let sealed = seal(&keys, tenant(), ROW, &"b".into()).await;
            assert_eq!(sealed, Err(SecretError::Unavailable), "{mood:?}");
            assert!(since.elapsed().as_secs() <= 10, "{mood:?}");
            // The start says it with the name of the setting.
            let since = Instant::now();
            refused(vault.connect(KEY).await);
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
        // The version was disabled or deleted, or the role was taken away.
        for status in [401, 403, 404] {
            vault.mood(Mood::Answers(status));
            let error = opened(&keys, &envelope).await.unwrap_err();
            let SecretError::Config(text) = &error else {
                panic!("{status}: {error:?}");
            };
            assert!(text.contains("version"), "{text}");
            assert!(is_clean(&format!("{error} {error:?}")), "{text}");
        }
        // The vault itself says that these bytes are none of its own.
        vault.mood(Mood::Answers(400));
        assert_eq!(opened(&keys, &envelope).await, Err(SecretError::Broken));
        // 3 bytes in place of a data key.
        vault.mood(Mood::Says(r#"{"value":"AAEC"}"#));
        assert_eq!(opened(&keys, &envelope).await, Err(SecretError::Broken));
        // Sealed under another version than the envelope would name.
        vault.mood(Mood::Says(
            r#"{"kid":"https://test.vault.azure.net/keys/master/fedcba9876543210fedcba9876543210","value":"AAEC"}"#,
        ));
        let sealed = seal(&keys, tenant(), ROW, &"b".into()).await;
        assert_eq!(sealed, Err(SecretError::Unavailable));
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_sign_in_stops_the_start_and_names_no_client() {
        let refusal = ErrorKind::HttpResponse {
            status: StatusCode::Unauthorized,
            error_code: Some("invalid_client".into()),
            raw_response: None,
        };
        for (kind, word) in [
            (refusal, "AZURE_"),
            (ErrorKind::Other, "AZURE_"),
            (ErrorKind::Connection, "network"),
        ] {
            let vault = Arc::new(Vault::default());
            let transport = Some(Transport::new(vault.clone()));
            let sign_in = Arc::new(SignIn(Some(kind)));
            let text = refused(KeyVault::connect(KEY, sign_in, transport).await);
            assert!(text.contains(word), "{text}");
            assert_eq!(vault.calls(), 0);
        }
    }

    #[test]
    fn ops_new_20_credential_follows_the_variables() {
        let sign_in = |set: &[(&str, &str)]| {
            let found = credential(|name| {
                let value = set.iter().find(|(key, _)| *key == name);
                value.map(|(_, value)| (*value).to_owned())
            });
            found.map(|(name, _)| name)
        };
        let tenant = ("AZURE_TENANT_ID", "11111111-1111-4111-8111-111111111111");
        let client = ("AZURE_CLIENT_ID", "22222222-2222-4222-8222-222222222222");
        let secret = ("AZURE_CLIENT_SECRET", "canary-secret");
        let file = ("AZURE_FEDERATED_TOKEN_FILE", "Cargo.toml");
        let no_file = ("AZURE_FEDERATED_TOKEN_FILE", "");
        for (set, name) in [
            (&[file, tenant, client, secret][..], "workload identity"),
            (&[no_file, tenant, client, secret], "client secret"),
            (&[tenant, client, secret], "client secret"),
            (&[client], "managed identity"),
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
        credential(env).unwrap();
        let vault = Arc::new(Vault::default());
        let keys = vault.connect(KEY).await.unwrap();
        let envelope = sealed(&keys, "canary-password").await;
        opened(&keys, &envelope).await.unwrap();
        for mood in [
            Mood::Answers(403),
            Mood::Answers(503),
            Mood::Says("canary"),
            Mood::Unreachable,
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
        assert!(written.len() >= 5, "{written:?}");
        for line in written {
            assert!(is_clean(line) && !line.contains(client), "{line}");
        }
        // Nothing at all holds what a token or a password opens.
        assert!(!text.contains("canary-password"));
        assert!(!text.contains(TOKEN), "{text}");
    }
}
