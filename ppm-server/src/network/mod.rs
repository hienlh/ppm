pub mod cloud;
pub mod cloudflared;
pub mod forward_hop;
pub mod frame_ancestors;
pub mod named_tunnel;
pub mod named_tunnel_core;
pub mod preview;
pub mod share_host;
pub mod share_host_serve;
pub mod supervisor_state;
pub mod tailscale;
pub mod tailscale_cli;
pub mod tailscale_forward;
pub(crate) mod tailscale_peers;
pub mod tunnel;
pub mod tunnel_registry;
pub mod tunnel_service;
pub mod tunnel_spawn;
pub mod tunnels;

use crate::Server;
use axum::Router;

#[derive(Clone)]
pub struct NetworkState {
    pub ppm_port: u16,
    pub active_tunnels: tunnel_spawn::ActiveTunnels,
    pub frame_ancestors: frame_ancestors::FrameAncestors,
    pub registry: tunnel_registry::TunnelRegistry,
    pub tailscale_forwards: tailscale_forward::TailscaleForwards,
    pub tunnel_service: tunnel_service::TunnelService,
    pub named_tunnel: named_tunnel::NamedTunnelState,
    pub share_host: share_host::ShareHostState,
    pub tailscale: tailscale::TailscaleState,
    pub cloud: cloud::CloudState,
}

impl Default for NetworkState {
    fn default() -> Self {
        Self::with_port(0)
    }
}

impl NetworkState {
    pub fn with_port(port: u16) -> Self {
        let cloud = cloud::CloudState::default();
        let tunnel_service = tunnel_service::TunnelService::with_cloud(cloud.clone());
        Self {
            ppm_port: port,
            active_tunnels: Default::default(),
            frame_ancestors: Default::default(),
            registry: Default::default(),
            tailscale_forwards: Default::default(),
            tunnel_service,
            named_tunnel: Default::default(),
            share_host: Default::default(),
            tailscale: Default::default(),
            cloud,
        }
    }

    /// Stops server-owned network children and background cloud sync on graceful server exit.
    /// Supervisor-managed tunnels (and recorded tunnels when `.restarting` is present) are left intact.
    pub async fn shutdown(&self, home: &std::path::Path) {
        tokio::join!(
            self.tunnel_service.shutdown(home),
            self.active_tunnels.stop_all_and_wait(),
            self.tailscale_forwards.stop_all_and_wait(),
            self.share_host.shutdown(),
        );
        self.cloud.stop_heartbeat();
    }
}

fn finish(r: Router<Server>) -> Router<Server> {
    r.fallback(crate::static_files::unmatched_req)
        .method_not_allowed_fallback(crate::static_files::unmatched_req)
}

pub fn routes() -> Router<Server> {
    Router::new()
        .nest("/api/preview", finish(preview::routes()))
        .nest("/api/tunnels", finish(tunnels::routes()))
        .nest(
            "/api/tunnel",
            finish(tunnel::routes().merge(named_tunnel::routes())),
        )
        .nest("/api/share-host", finish(share_host::routes()))
        .nest("/api/tailscale", finish(tailscale::routes()))
        .nest("/api/cloud", finish(cloud::routes()))
}
