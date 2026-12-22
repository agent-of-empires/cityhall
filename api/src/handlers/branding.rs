//! Public, unauthenticated operator branding for the web bundle.

use axum::Json;

use crate::branding::Branding;

/// GET /api/branding
pub async fn get() -> Json<Branding> {
    Json(Branding::from_env())
}
