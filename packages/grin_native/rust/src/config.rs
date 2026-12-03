//! Wallet, node and SOCKS5 proxy configuration, plus the node client type
//! every wallet in this crate is built with.

use std::collections::HashMap;
use std::fmt;
use std::net::SocketAddr;
use std::str::FromStr;
use std::time::{Duration, Instant};

use grin_core::core::{Transaction, TxKernel};
use grin_core::global::ChainTypes;
use grin_util::secp::pedersen;
use grin_wallet_impls::HTTPNodeClient;
use grin_wallet_libwallet::{Error as LibwalletError, NodeClient, NodeVersionInfo};
use serde::Deserialize;

use crate::error::{GrinError, GrinErrorCode, MAX_HEIGHT};

/// Request timeout used when the caller does not give one.
pub const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 30;

/// reqwest proxy scheme. `socks5h` resolves names (including .onion) on the
/// proxy side, so no DNS query leaves the device.
const SOCKS_SCHEME: &str = "socks5h://";

/// Maps the FFI `network: u8` to a chain type. The numbering is our own and
/// does not follow the order of `ChainTypes`.
pub fn chain_type_from_u8(network: u8) -> Result<ChainTypes, GrinError> {
    match network {
        0 => Ok(ChainTypes::Mainnet),
        1 => Ok(ChainTypes::Testnet),
        2 => Ok(ChainTypes::UserTesting),
        3 => Ok(ChainTypes::AutomatedTesting),
        n => Err(GrinError::invalid_argument(format!(
            "network must be 0 (mainnet), 1 (testnet), 2 (user testing) or 3 (automated testing), got {n}"
        ))),
    }
}

/// `config_json` accepted by `grin_wallet_create` and `grin_wallet_open`.
/// Unknown keys are ignored so newer callers can add fields.
#[derive(Deserialize)]
pub struct WalletConfigJson {
    pub wallet_dir: String,
    pub network: u8,
    pub node_url: String,
    #[serde(default)]
    pub node_api_secret: Option<String>,
    #[serde(default)]
    pub socks_proxy: Option<String>,
    #[serde(default)]
    pub request_timeout_secs: Option<u64>,
    /// False keeps the wallet off the network: no node call and no HTTP
    /// send is made. Missing or null means true.
    #[serde(default)]
    pub network_enabled: Option<bool>,
}

/// Shown in place of the node API secret by the `Debug` impls.
const REDACTED: &str = "<redacted>";

impl fmt::Debug for WalletConfigJson {
    // Written by hand so the node API secret never reaches a log.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WalletConfigJson")
            .field("wallet_dir", &self.wallet_dir)
            .field("network", &self.network)
            .field("node_url", &self.node_url)
            .field(
                "node_api_secret",
                &self.node_api_secret.as_ref().map(|_| REDACTED),
            )
            .field("socks_proxy", &self.socks_proxy)
            .field("request_timeout_secs", &self.request_timeout_secs)
            .field("network_enabled", &self.network_enabled)
            .finish()
    }
}

/// Validated form of `WalletConfigJson`.
#[derive(Debug)]
pub struct WalletConfig {
    pub wallet_dir: String,
    pub chain_type: ChainTypes,
    pub node: NodeSettings,
}

impl WalletConfig {
    pub fn parse(json: &str) -> Result<Self, GrinError> {
        let raw: WalletConfigJson = serde_json::from_str(json)?;
        let chain_type = chain_type_from_u8(raw.network)?;
        if raw.wallet_dir.trim().is_empty() {
            return Err(GrinError::invalid_argument("wallet_dir must not be empty"));
        }
        let timeout = match raw.request_timeout_secs {
            None => DEFAULT_REQUEST_TIMEOUT_SECS,
            Some(0) => {
                return Err(GrinError::invalid_argument(
                    "request_timeout_secs must be greater than zero",
                ))
            }
            Some(t) => t,
        };
        let node = NodeSettings::new(
            &raw.node_url,
            raw.node_api_secret.as_deref(),
            raw.socks_proxy.as_deref(),
            Duration::from_secs(timeout),
            raw.network_enabled.unwrap_or(true),
        )?;
        Ok(WalletConfig {
            wallet_dir: raw.wallet_dir,
            chain_type,
            node,
        })
    }
}

/// Node connection settings kept per session.
#[derive(Clone)]
pub struct NodeSettings {
    pub url: String,
    pub api_secret: Option<String>,
    pub socks_proxy: Option<SocketAddr>,
    pub timeout: Duration,
    /// False when the wallet must not contact the node or send over HTTP.
    pub enabled: bool,
    /// The node answered that its chain starts with the wallet's genesis
    /// block. Settings made by `new` start unchecked.
    pub chain_checked: bool,
    /// The node did not answer the chain check; it is not asked again
    /// before this time, so a node that never answers costs one timeout per
    /// [`CHAIN_CHECK_RETRY`] rather than one per call.
    pub chain_check_retry_at: Option<Instant>,
}

/// How long after a chain check the node did not answer it is tried again.
pub const CHAIN_CHECK_RETRY: Duration = Duration::from_secs(300);

impl fmt::Debug for NodeSettings {
    // Written by hand so the node API secret never reaches a log.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NodeSettings")
            .field("url", &self.url)
            .field("api_secret", &self.api_secret.as_ref().map(|_| REDACTED))
            .field("socks_proxy", &self.socks_proxy)
            .field("timeout", &self.timeout)
            .field("enabled", &self.enabled)
            .field("chain_checked", &self.chain_checked)
            .field("chain_check_retry_at", &self.chain_check_retry_at)
            .finish()
    }
}

impl NodeSettings {
    /// Validates the URL and proxy. Empty strings count as absent for the
    /// secret and the proxy. The URL is checked even when `enabled` is
    /// false.
    pub fn new(
        url: &str,
        api_secret: Option<&str>,
        socks_proxy: Option<&str>,
        timeout: Duration,
        enabled: bool,
    ) -> Result<Self, GrinError> {
        let url = validate_node_url(url)?;
        let api_secret = api_secret.filter(|s| !s.is_empty()).map(str::to_owned);
        let socks_proxy = match socks_proxy.map(str::trim).filter(|s| !s.is_empty()) {
            Some(p) => Some(parse_socks_proxy(p)?),
            None => None,
        };
        Ok(NodeSettings {
            url,
            api_secret,
            socks_proxy,
            timeout,
            enabled,
            chain_checked: false,
            chain_check_retry_at: None,
        })
    }

    /// Whether `other` reaches the same node the same way.
    pub fn same_endpoint(&self, other: &NodeSettings) -> bool {
        self.url == other.url
            && self.api_secret == other.api_secret
            && self.socks_proxy == other.socks_proxy
            && self.enabled == other.enabled
    }

    /// The node client for a wallet with these settings: HTTP, or one that
    /// refuses every call when the network is turned off.
    pub fn node_client(&self) -> Result<FfiNodeClient, GrinError> {
        if self.enabled {
            Ok(FfiNodeClient::Http(self.http_client()?))
        } else {
            Ok(FfiNodeClient::Disabled(DisabledNodeClient {
                url: self.url.clone(),
                api_secret: self.api_secret.clone(),
            }))
        }
    }

    /// Fails with a Node error when the network is turned off.
    pub fn require_enabled(&self) -> Result<(), GrinError> {
        if self.enabled {
            Ok(())
        } else {
            Err(network_disabled())
        }
    }

    /// Builds an HTTP node client, routed through the SOCKS proxy if set.
    pub fn http_client(&self) -> Result<HTTPNodeClient, GrinError> {
        let proxy = self.socks_proxy.map(|addr| (addr, SOCKS_SCHEME));
        HTTPNodeClient::new_proxy(&self.url, self.api_secret.clone(), proxy, self.timeout).map_err(
            |e| {
                GrinError::new(
                    GrinErrorCode::Node,
                    format!("could not build the node HTTP client: {e}"),
                )
            },
        )
    }
}

fn validate_node_url(url: &str) -> Result<String, GrinError> {
    let url = url.trim();
    let parsed = url::Url::parse(url)
        .map_err(|e| GrinError::invalid_argument(format!("node_url is not a valid URL: {e}")))?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(GrinError::invalid_argument(
            "node_url must start with http:// or https://",
        ));
    }
    if parsed.host_str().is_none_or(str::is_empty) {
        return Err(GrinError::invalid_argument("node_url has no host"));
    }
    // reqwest puts the whole URL in its error text and HTTPNodeClient logs
    // it, so a user:pass@ part would end up in Node errors and on stderr.
    // The message does not repeat the URL.
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(GrinError::invalid_argument(
            "node_url must not contain credentials (user:pass@); pass the node API secret in node_api_secret",
        ));
    }
    // HTTPNodeClient appends "/v2/foreign" itself.
    Ok(url.trim_end_matches('/').to_owned())
}

/// Parses "host:port" (optionally prefixed with socks5h:// or socks5://).
/// Only IPv4 literals are accepted: a host name would need a local DNS query
/// to turn into the `SocketAddr` HTTPNodeClient wants, and the fork formats
/// the proxy URL without IPv6 brackets.
pub fn parse_socks_proxy(input: &str) -> Result<SocketAddr, GrinError> {
    let rest = input
        .strip_prefix("socks5h://")
        .or_else(|| input.strip_prefix("socks5://"))
        .unwrap_or(input)
        .trim_end_matches('/');
    let addr = SocketAddr::from_str(rest).map_err(|_| {
        GrinError::invalid_argument(format!(
            "socks_proxy must be an IPv4 address and port such as 127.0.0.1:9050, got {input:?}"
        ))
    })?;
    if addr.is_ipv6() {
        return Err(GrinError::invalid_argument(
            "socks_proxy must be an IPv4 address; IPv6 proxies are not supported",
        ));
    }
    if addr.port() == 0 {
        return Err(GrinError::invalid_argument(
            "socks_proxy port must not be 0",
        ));
    }
    Ok(addr)
}

/// Message of the Node error returned while the network is turned off.
pub const NETWORK_DISABLED: &str = "network access is turned off for this wallet";

/// The Node error for a call that needs the network while it is turned off.
/// `details.reason` lets a caller tell it from an unreachable node.
pub fn network_disabled() -> GrinError {
    GrinError::new(GrinErrorCode::Node, NETWORK_DISABLED)
        .with_details(serde_json::json!({ "reason": "network_disabled" }))
}

/// Excess of the coinbase kernel in grin_core's `genesis_main()`.
const MAINNET_GENESIS_KERNEL: &str =
    "096385d86c5cfda718aa0b7295be0adf7e5ac051edfe130593a2a257f09f78a3b1";
/// Excess of the coinbase kernel in grin_core's `genesis_test()`.
const TESTNET_GENESIS_KERNEL: &str =
    "08df2f1d996cee37715d9ac0a0f3b13aae508d1101945acb8044954aee30960be9";

/// The excess of the genesis block's kernel on `chain`, or None for the test
/// chains, whose nodes are not checked. Kept as constants because building
/// grin_core's genesis blocks needs a chain type set on the calling thread.
pub(crate) fn genesis_kernel_excess(chain: ChainTypes) -> Option<pedersen::Commitment> {
    let hex = match chain {
        ChainTypes::Mainnet => MAINNET_GENESIS_KERNEL,
        ChainTypes::Testnet => TESTNET_GENESIS_KERNEL,
        _ => return None,
    };
    grin_util::from_hex(hex)
        .ok()
        .map(pedersen::Commitment::from_vec)
}

/// Whether the chain `client` serves starts with `chain`'s genesis block.
/// Both networks answer `get_version` and `get_tip`, so the node is asked
/// for the genesis kernel at height 0. Err when the node did not answer.
pub(crate) fn node_on_chain<C: NodeClient>(
    client: &mut C,
    chain: ChainTypes,
) -> Result<bool, LibwalletError> {
    let Some(excess) = genesis_kernel_excess(chain) else {
        return Ok(true);
    };
    Ok(matches!(
        client.get_kernel(&excess, None, Some(0))?,
        Some((_, 0, _))
    ))
}

/// The Node error for a node on another chain than the wallet's.
pub fn wrong_network(chain: ChainTypes) -> GrinError {
    let name = match chain {
        ChainTypes::Mainnet => "mainnet",
        ChainTypes::Testnet => "testnet",
        _ => "this wallet's chain",
    };
    GrinError::new(
        GrinErrorCode::Node,
        format!("the node is not on {name}: it does not have that chain's genesis block"),
    )
    .with_details(serde_json::json!({ "reason": "wrong_network" }))
}

/// Node client of a wallet whose network is turned off. It keeps the URL
/// and secret so `NodeClient` can report them, and fails every request
/// without opening a connection.
#[derive(Clone)]
pub struct DisabledNodeClient {
    url: String,
    api_secret: Option<String>,
}

impl DisabledNodeClient {
    fn refused<T>() -> Result<T, LibwalletError> {
        Err(LibwalletError::ClientCallback(NETWORK_DISABLED.to_owned()))
    }
}

impl NodeClient for DisabledNodeClient {
    fn node_url(&self) -> &str {
        &self.url
    }

    fn set_node_url(&mut self, node_url: &str) {
        self.url = node_url.to_owned();
    }

    fn node_api_secret(&self) -> Option<String> {
        self.api_secret.clone()
    }

    fn set_node_api_secret(&mut self, node_api_secret: Option<String>) {
        self.api_secret = node_api_secret;
    }

    fn post_tx(&self, _tx: &Transaction, _fluff: bool) -> Result<(), LibwalletError> {
        Self::refused()
    }

    fn get_version_info(&mut self) -> Option<NodeVersionInfo> {
        None
    }

    fn get_chain_tip(&self) -> Result<(u64, String), LibwalletError> {
        Self::refused()
    }

    fn get_kernel(
        &mut self,
        _excess: &pedersen::Commitment,
        _min_height: Option<u64>,
        _max_height: Option<u64>,
    ) -> Result<Option<(TxKernel, u64, u64)>, LibwalletError> {
        Self::refused()
    }

    fn get_outputs_from_node(
        &self,
        _wallet_outputs: Vec<pedersen::Commitment>,
    ) -> Result<HashMap<pedersen::Commitment, (String, u64, u64)>, LibwalletError> {
        Self::refused()
    }

    #[allow(clippy::type_complexity)]
    fn get_outputs_by_pmmr_index(
        &self,
        _start_height: u64,
        _end_height: Option<u64>,
        _max_outputs: u64,
    ) -> Result<
        (
            u64,
            u64,
            Vec<(pedersen::Commitment, pedersen::RangeProof, bool, u64, u64)>,
        ),
        LibwalletError,
    > {
        Self::refused()
    }

    fn height_range_to_pmmr_indices(
        &self,
        _start_height: u64,
        _end_height: Option<u64>,
    ) -> Result<(u64, u64), LibwalletError> {
        Self::refused()
    }
}

/// The node client inside every wallet. Production wallets talk HTTP; with
/// the `test-utils` feature, test wallets talk to the in-process chain. One
/// enum keeps a single concrete wallet type, so test wallets run through the
/// same session registry and entry points as real ones.
#[derive(Clone)]
pub enum FfiNodeClient {
    Http(HTTPNodeClient),
    Disabled(DisabledNodeClient),
    #[cfg(feature = "test-utils")]
    Local(crate::test_support::TestNodeClient),
}

/// Refuses a chain height no real chain can have. libwallet adds to the tip
/// height unchecked (TTL cutoffs, scan ranges), and the height is reported
/// as a JSON integer.
pub(crate) fn check_tip_height(height: u64) -> Result<(), LibwalletError> {
    if height > MAX_HEIGHT {
        return Err(LibwalletError::ClientCallback(format!(
            "the node reported an impossible chain height ({height})"
        )));
    }
    Ok(())
}

macro_rules! delegate {
    ($self:ident, $c:ident => $e:expr) => {
        match $self {
            FfiNodeClient::Http($c) => $e,
            FfiNodeClient::Disabled($c) => $e,
            #[cfg(feature = "test-utils")]
            FfiNodeClient::Local($c) => $e,
        }
    };
}

impl NodeClient for FfiNodeClient {
    fn node_url(&self) -> &str {
        delegate!(self, c => c.node_url())
    }

    fn set_node_url(&mut self, node_url: &str) {
        delegate!(self, c => c.set_node_url(node_url))
    }

    fn node_api_secret(&self) -> Option<String> {
        delegate!(self, c => c.node_api_secret())
    }

    fn set_node_api_secret(&mut self, node_api_secret: Option<String>) {
        delegate!(self, c => c.set_node_api_secret(node_api_secret))
    }

    fn post_tx(&self, tx: &Transaction, fluff: bool) -> Result<(), LibwalletError> {
        delegate!(self, c => c.post_tx(tx, fluff))
    }

    fn get_version_info(&mut self) -> Option<NodeVersionInfo> {
        delegate!(self, c => c.get_version_info())
    }

    fn get_chain_tip(&self) -> Result<(u64, String), LibwalletError> {
        let (height, hash) = delegate!(self, c => c.get_chain_tip())?;
        check_tip_height(height)?;
        Ok((height, hash))
    }

    fn get_kernel(
        &mut self,
        excess: &pedersen::Commitment,
        min_height: Option<u64>,
        max_height: Option<u64>,
    ) -> Result<Option<(TxKernel, u64, u64)>, LibwalletError> {
        delegate!(self, c => c.get_kernel(excess, min_height, max_height))
    }

    fn get_outputs_from_node(
        &self,
        wallet_outputs: Vec<pedersen::Commitment>,
    ) -> Result<HashMap<pedersen::Commitment, (String, u64, u64)>, LibwalletError> {
        delegate!(self, c => c.get_outputs_from_node(wallet_outputs))
    }

    #[allow(clippy::type_complexity)]
    fn get_outputs_by_pmmr_index(
        &self,
        start_height: u64,
        end_height: Option<u64>,
        max_outputs: u64,
    ) -> Result<
        (
            u64,
            u64,
            Vec<(pedersen::Commitment, pedersen::RangeProof, bool, u64, u64)>,
        ),
        LibwalletError,
    > {
        delegate!(self, c => c.get_outputs_by_pmmr_index(start_height, end_height, max_outputs))
    }

    fn height_range_to_pmmr_indices(
        &self,
        start_height: u64,
        end_height: Option<u64>,
    ) -> Result<(u64, u64), LibwalletError> {
        delegate!(self, c => c.height_range_to_pmmr_indices(start_height, end_height))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tip_height_has_to_fit_a_signed_word() {
        assert!(check_tip_height(0).is_ok());
        assert!(check_tip_height(MAX_HEIGHT).is_ok());
        for height in [MAX_HEIGHT + 1, u64::MAX] {
            let e = GrinError::from(check_tip_height(height).unwrap_err());
            assert_eq!(e.code, GrinErrorCode::Node);
            assert!(
                e.message.contains("impossible chain height"),
                "{}",
                e.message
            );
        }
    }

    #[test]
    fn network_mapping() {
        assert_eq!(chain_type_from_u8(0).unwrap(), ChainTypes::Mainnet);
        assert_eq!(chain_type_from_u8(1).unwrap(), ChainTypes::Testnet);
        assert_eq!(chain_type_from_u8(2).unwrap(), ChainTypes::UserTesting);
        assert_eq!(chain_type_from_u8(3).unwrap(), ChainTypes::AutomatedTesting);
        assert_eq!(
            chain_type_from_u8(4).unwrap_err().code,
            GrinErrorCode::InvalidArgument
        );
    }

    #[test]
    fn socks_proxy_parsing() {
        assert_eq!(
            parse_socks_proxy("127.0.0.1:9050").unwrap(),
            "127.0.0.1:9050".parse().unwrap()
        );
        assert!(parse_socks_proxy("socks5h://127.0.0.1:9050").is_ok());
        assert!(parse_socks_proxy("localhost:9050").is_err());
        assert!(parse_socks_proxy("[::1]:9050").is_err());
        assert!(parse_socks_proxy("127.0.0.1").is_err());
        assert!(parse_socks_proxy("127.0.0.1:0").is_err());
    }

    #[test]
    fn config_parsing() {
        let c = WalletConfig::parse(
            r#"{"wallet_dir":"/tmp/w","network":1,"node_url":"https://n.example/","socks_proxy":""}"#,
        )
        .unwrap();
        assert_eq!(c.chain_type, ChainTypes::Testnet);
        assert_eq!(c.node.url, "https://n.example");
        assert!(c.node.socks_proxy.is_none());
        assert_eq!(c.node.timeout, Duration::from_secs(30));
        assert!(c.node.enabled);
        assert!(matches!(
            c.node.node_client().unwrap(),
            FfiNodeClient::Http(_)
        ));

        for (value, enabled) in [("true", true), ("null", true), ("false", false)] {
            let c = WalletConfig::parse(&format!(
                r#"{{"wallet_dir":"/w","network":0,"node_url":"http://a","network_enabled":{value}}}"#
            ))
            .unwrap();
            assert_eq!(c.node.enabled, enabled, "{value}");
        }
        let off = WalletConfig::parse(
            r#"{"wallet_dir":"/w","network":0,"node_url":"http://a/","network_enabled":false}"#,
        )
        .unwrap();
        let e = off.node.require_enabled().unwrap_err();
        assert_eq!(e.code, GrinErrorCode::Node);
        assert_eq!(e.details.unwrap()["reason"], "network_disabled");
        // The disabled client answers without a connection and keeps the URL.
        let client = off.node.node_client().unwrap();
        assert!(matches!(client, FfiNodeClient::Disabled(_)));
        assert_eq!(client.node_url(), "http://a");
        let e: GrinError = client.get_chain_tip().unwrap_err().into();
        assert_eq!(e.code, GrinErrorCode::Node);
        assert_eq!(e.details.unwrap()["reason"], "network_disabled");
        let e = WalletConfig::parse(
            r#"{"wallet_dir":"/w","network":0,"node_url":"ftp://a","network_enabled":false}"#,
        )
        .unwrap_err();
        assert_eq!(e.code, GrinErrorCode::InvalidArgument);

        let e = WalletConfig::parse("{").unwrap_err();
        assert_eq!(e.code, GrinErrorCode::Json);
        let e = WalletConfig::parse(r#"{"wallet_dir":"/w","network":9,"node_url":"http://a"}"#)
            .unwrap_err();
        assert_eq!(e.code, GrinErrorCode::InvalidArgument);
        let e = WalletConfig::parse(r#"{"wallet_dir":"/w","network":0,"node_url":"ftp://a"}"#)
            .unwrap_err();
        assert_eq!(e.code, GrinErrorCode::InvalidArgument);
        let e = WalletConfig::parse(
            r#"{"wallet_dir":"/w","network":0,"node_url":"http://a","request_timeout_secs":0}"#,
        )
        .unwrap_err();
        assert_eq!(e.code, GrinErrorCode::InvalidArgument);
    }

    #[test]
    fn node_url_with_credentials_is_refused() {
        for url in [
            "https://user:hunter2@n.example",
            "https://user@n.example:3413/",
            "http://:hunter2@n.example",
        ] {
            let e = validate_node_url(url).unwrap_err();
            assert_eq!(e.code, GrinErrorCode::InvalidArgument, "{url}");
            assert!(e.message.contains("node_api_secret"), "{}", e.message);
            assert!(!e.message.contains("hunter2"), "{}", e.message);
            assert!(e.details.is_none());

            let json = serde_json::json!({"wallet_dir": "/w", "network": 0, "node_url": url});
            let e = WalletConfig::parse(&json.to_string()).unwrap_err();
            assert_eq!(e.code, GrinErrorCode::InvalidArgument, "{url}");
            // grin_node_test_connection and grin_wallet_update_network go
            // through NodeSettings::new as well.
            let e = NodeSettings::new(url, None, None, Duration::from_secs(1), true).unwrap_err();
            assert_eq!(e.code, GrinErrorCode::InvalidArgument, "{url}");
        }
        // An @ in the path is not userinfo.
        assert_eq!(
            validate_node_url("https://n.example/a@b").unwrap(),
            "https://n.example/a@b"
        );
    }

    #[test]
    fn debug_never_prints_the_api_secret() {
        let json = r#"{"wallet_dir":"/w","network":0,"node_url":"http://a","node_api_secret":"hunter2-secret"}"#;
        let raw: WalletConfigJson = serde_json::from_str(json).unwrap();
        let c = WalletConfig::parse(json).unwrap();
        assert_eq!(c.node.api_secret.as_deref(), Some("hunter2-secret"));
        for text in [
            format!("{raw:?}"),
            format!("{c:?}"),
            format!("{:?}", c.node),
        ] {
            assert!(!text.contains("hunter2"), "{text}");
            assert!(text.contains(REDACTED), "{text}");
        }
    }

    #[test]
    fn genesis_kernels_match_grin_core() {
        grin_core::global::set_local_chain_type(ChainTypes::Mainnet);
        let main = grin_core::genesis::genesis_main();
        assert_eq!(
            genesis_kernel_excess(ChainTypes::Mainnet),
            Some(main.kernels()[0].excess)
        );
        grin_core::global::set_local_chain_type(ChainTypes::Testnet);
        let test = grin_core::genesis::genesis_test();
        assert_eq!(
            genesis_kernel_excess(ChainTypes::Testnet),
            Some(test.kernels()[0].excess)
        );
        assert_eq!(genesis_kernel_excess(ChainTypes::AutomatedTesting), None);
        assert_eq!(genesis_kernel_excess(ChainTypes::UserTesting), None);
    }
}
