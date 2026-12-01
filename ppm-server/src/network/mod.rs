pub mod cloudflared;
pub mod forward_hop;
pub mod frame_ancestors;
pub mod preview;
pub mod tunnel_spawn;

use crate::Server;
use axum::Router;

#[derive(Clone, Default)]
pub struct NetworkState {
    pub active_tunnels: tunnel_spawn::ActiveTunnels,
    pub frame_ancestors: frame_ancestors::FrameAncestors,
}

pub fn routes() -> Router<Server> {
    Router::new().merge(preview::routes())
}
