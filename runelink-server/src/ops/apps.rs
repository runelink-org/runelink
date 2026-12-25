use runelink_types::app::{
    AppAuthorization, AppAuthorizationPreview, AppAuthorizationRequest,
    NewAppAuthorization,
};

use crate::{
    auth::Session,
    auth_service,
    error::{ApiError, ApiResult},
    oauth::{self, Approval},
    ops,
    state::AppState,
};

/// Check an app's request to be connected, before the user decides.
pub async fn preview_authorization(
    state: &AppState,
    request: AppAuthorizationRequest,
) -> ApiResult<AppAuthorizationPreview> {
    let request = oauth::check_request(state, request).await?;
    let error = request
        .problem
        .map_or("access_denied", |problem| problem.code);
    Ok(AppAuthorizationPreview {
        deny_url: request
            .redirect_url(&state.config.public_url, ("error", error)),
        problem: request.problem.map(|problem| problem.reason.into()),
        app_name: request.app_name,
    })
}

/// Let an app log in as the user, or as one of their linked accounts.
pub async fn authorize(
    state: &AppState,
    session: &Session,
    new_authorization: NewAppAuthorization,
) -> ApiResult<AppAuthorization> {
    let approved_by = session.client_auth()?.clone();
    let user_ref = match new_authorization.linked_account_name {
        Some(name) => {
            ops::logins::get_linked_account(state, session, &name)
                .await?
                .0
        }
        None => approved_by.user_ref.clone(),
    };
    let request =
        oauth::check_request(state, new_authorization.request).await?;
    if let Some(problem) = request.problem {
        return Err(ApiError::BadRequest(problem.reason.into()));
    }
    let code = auth_service::generate_token();
    let redirect_url =
        request.redirect_url(&state.config.public_url, ("code", &code));
    state.authorization_codes.insert(
        code,
        Approval {
            approved_by,
            user_ref,
            app_name: request.app_name,
            // The rest has served its purpose, and can be of any length.
            request: AppAuthorizationRequest {
                state: None,
                resource: None,
                ..request.request
            },
        },
    );
    Ok(AppAuthorization { redirect_url })
}
