# GhostHand

GhostHand is a self-hosted AI remote device control and automation platform.

It uses a central controller and lightweight device agents connected via MCP-over-WSS, enabling natural-language task execution, screen/UI observation, and remote automation across Windows, Android, and Linux devices.

## Audio deployment

The controller image defaults to `GOMEMLIMIT=256MiB` for JavaScript music-source validation. Override it in the deployment environment according to the controller's available memory.

Set `GH_MUSIC_PROXY_URL` independently on the controller and on each Windows or Android Core that needs a proxy. The controller does not distribute its proxy settings to nodes. The Web audio settings can delegate validation to an online node that advertises support for it. To opt in to `HTTP_PROXY` and `HTTPS_PROXY` fallback, set `GH_MUSIC_USE_SYSTEM_PROXY=true`. Configure a trusted proxy that resolves target hosts and enforces its own destination restrictions. To allow direct connections through a TUN adapter that uses `198.18.0.0/15` fake addresses, set `GH_MUSIC_ALLOW_FAKE_IP=true` on that host.
