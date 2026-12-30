# GhostHand

GhostHand is a self-hosted AI remote device control and automation platform.

It uses a central controller and lightweight device agents connected via MCP-over-WSS, enabling natural-language task execution, screen/UI observation, and remote automation across Windows, Android, and Linux devices.

## SSH through a Windows or Linux agent

Upgrade the controller, web interface and relay agent together. Building the Core agent requires Rust 1.89 or later. The agent advertises `ssh_relay_v1` and uses an embedded SSH client. The controller's direct SSH mode still uses OpenSSH.

Select a trusted relay that can reach the target. On first connection, verify the displayed SHA-256 host key fingerprint against a trusted source before confirming it in the device page. Only then does the controller send the password or unencrypted private key to the relay over WSS. The target needs a Unix shell and `uname`. Interactive terminals require PTY access and the web file manager requires SFTP v3.

The controller's schema v20 records which confirmed relay connections to restore after a network interruption or restart. Authentication rejection, host key changes and a manual disconnect stop recovery. Reopen interrupted terminals and check the outcome of pending writes before retrying. The controller never replays their input or commands.

## Direct MCP access on a private host

By default, remote MCP clients use the HTTPS origin. For a service such as Hermes on the same host as the controller, set `GH_MCP_HTTP_IPS` to the exact source IP the controller sees on the TCP connection. Docker Compose needs the variable under the controller service's `environment` section:

```yaml
      GH_MCP_HTTP_IPS: ${GH_MCP_HTTP_IPS:-}
```

Set the value in the deployment's `.env` file, recreate the controller, then switch the client's URL to `http://<private-host>:<port>/api/mcp`. Keep its existing Bearer authorization header. Exclude that destination from any HTTP proxy. Leave `GH_PUBLIC_URL` and `GH_TRUSTED_PROXIES` unchanged.

The list accepts comma-separated loopback, RFC 1918 or IPv6 unique-local addresses. Proxy addresses and CIDRs are invalid. If `GH_ADMIN_IPS` is set, it must also allow the client. Direct requests with cookies, Origin or forwarding headers are rejected. Web administration and other remote clients still require HTTPS.

HTTP exposes the token and tool traffic to anyone who can observe the connection. Keep the route on the same machine or inside an encrypted tunnel with a dedicated source IP. Avoid shared NAT gateways. To disable direct access, switch the client back to HTTPS, clear the list and recreate the controller.

## Audio deployment

Set `GH_MUSIC_PROXY_URL` independently on the controller and on each Windows or Android Core that needs a proxy. The controller does not distribute its proxy settings to nodes. The Web audio settings can delegate validation to an online node that advertises support for it. To opt in to `HTTP_PROXY` and `HTTPS_PROXY` fallback, set `GH_MUSIC_USE_SYSTEM_PROXY=true`. Configure a trusted proxy that resolves target hosts and enforces its own destination restrictions. To allow direct connections through a TUN adapter that uses `198.18.0.0/15` fake addresses, set `GH_MUSIC_ALLOW_FAKE_IP=true` on that host.
