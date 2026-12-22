//! Public, unauthenticated operator branding for the web bundle.

use axum::extract::State;
use axum::Json;

use crate::branding::Branding;
use crate::state::AppState;

/// GET /api/branding
pub async fn get(State(state): State<AppState>) -> Json<Branding> {
    Json(state.branding.clone())
}
