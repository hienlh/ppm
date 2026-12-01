pub mod cloudflared;
pub mod forward_hop;
pub mod frame_ancestors;
pub mod named_tunnel;
pub mod named_tunnel_core;
pub mod preview;
pub mod share_host;
pub mod supervisor_state;
pub mod tailscale_cli;
pub mod tailscale_forward;
pub mod tunnel;
pub mod tunnel_registry;
pub mod tunnel_service;
pub mod tunnel_spawn;
pub mod tunnels;

use crate::Server;
use axum::Router;

#[derive(Clone, Default)]
pub struct NetworkState {
    pub active_tunnels: tunnel_spawn::ActiveTunnels,
    pub frame_ancestors: frame_ancestors::FrameAncestors,
    pub registry: tunnel_registry::TunnelRegistry,
    pub tailscale_forwards: tailscale_forward::TailscaleForwards,
    pub tunnel_service: tunnel_service::TunnelService,
    pub named_tunnel: named_tunnel::NamedTunnelState,
    pub share_host: share_host::ShareHostState,
}

pub fn routes() -> Router<Server> {
    Router::new()
        .merge(preview::routes())
        .merge(tunnels::routes())
        .merge(tunnel::routes())
        .merge(named_tunnel::routes())
        .merge(share_host::routes())
}
