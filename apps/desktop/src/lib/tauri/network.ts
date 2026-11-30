// Network status, proxy and relay credentials.
import { call } from "./runtime.ts";
import type { ConnectionTest, NetworkStatus, ProxyCredentials, RelayTokenState } from "./types.ts";

export const networkApi = {
  /** How requests leave this computer now (`network_status` events bring changes). */
  networkStatus(): Promise<NetworkStatus> {
    return call<NetworkStatus>("get_network_status");
  },
  /** Reach the relay, the default storage and the update manifest; up to about 15 s. */
  testNetwork(): Promise<ConnectionTest> {
    return call<ConnectionTest>("test_network");
  },
  proxyCredentials(): Promise<ProxyCredentials> {
    return call<ProxyCredentials>("get_proxy_credentials");
  },
  /** Saved in the keychain; an empty password removes the saved one. */
  setProxyPassword(password: string): Promise<ProxyCredentials> {
    return call<ProxyCredentials>("set_proxy_password", { password: password || null });
  },
  listRelayTokens(): Promise<RelayTokenState[]> {
    return call<RelayTokenState[]>("list_relay_tokens");
  },
  /** Saved in the keychain for a relay of `network.relays`; empty removes it. Next start. */
  setRelayToken(url: string, token: string): Promise<RelayTokenState[]> {
    return call<RelayTokenState[]>("set_relay_token", { url, token: token || null });
  },
};
