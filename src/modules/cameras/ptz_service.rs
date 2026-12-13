use std::time::Duration;

use quick_xml::Reader;
use quick_xml::events::Event;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::app_state::AppState;
use crate::middlewares::audit_logger::log_audit_event;
use crate::middlewares::auth_guard::AuthUser;
use crate::modules::discovery::onvif_soap_client::{
    parse_capabilities_or_services, parse_media_profiles, rewrite_uri_host, send_onvif_soap,
    xml_escape,
};
use crate::utils::api_response::AppError;
use crate::utils::crypto_helper::decrypt_secret;
use crate::utils::ssrf_guard::validate_probe_url;

const GET_SERVICES_BODY: &str =
    r#"<tds:GetServices><tds:IncludeCapability>false</tds:IncludeCapability></tds:GetServices>"#;
const GET_PROFILES_BODY: &str = r#"<trt:GetProfiles/>"#;
const PTZ_AUTO_STOP_SECS: u64 = 3;

#[derive(Debug, Deserialize)]
pub struct PtzMoveRequest {
    pub pan: f64,
    pub tilt: f64,
    #[serde(default)]
    pub zoom: f64,
    pub timeout_secs: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub struct PtzStopRequest {
    pub pan_tilt: Option<bool>,
    pub zoom: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PtzPresetDto {
    pub token: String,
    pub name: String,
}

#[derive(Debug, Deserialize)]
pub struct PtzSavePresetRequest {
    pub name: String,
}

#[derive(Debug, Deserialize)]
pub struct PtzGotoPresetRequest {
    pub preset_token: String,
}

struct CameraPtzTarget {
    ptz_xaddr: String,
    onvif_xaddr: Option<String>,
    username: String,
    password: String,
}

async fn load_ptz_target(state: &AppState, camera_id: i64) -> Result<CameraPtzTarget, AppError> {
    let row = state.pool.read(|conn| {
        conn.query_row(
            "SELECT has_ptz, ptz_xaddr, onvif_xaddr, username, password_enc FROM cameras WHERE id = ?1",
            params![camera_id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)? == 1,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            },
        )
        .optional()
        .map_err(AppError::from)
    })?;

    let Some((has_ptz, ptz_opt, onvif_xaddr, username, pass_enc)) = row else {
        return Err(AppError::NotFound(format!(
            "Camera #{camera_id} không tồn tại"
        )));
    };
    if !has_ptz {
        return Err(AppError::BadRequest(
            "Camera này chưa bật hoặc không hỗ trợ điều khiển PTZ".into(),
        ));
    }
    let ptz_xaddr = ptz_opt
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::BadRequest("Camera chưa có địa chỉ ONVIF ptz_xaddr".into()))?;
    validate_probe_url(&ptz_xaddr)?;
    let password = decrypt_secret(&state.master_enc_key, &pass_enc)?;

    Ok(CameraPtzTarget {
        ptz_xaddr,
        onvif_xaddr,
        username,
        password,
    })
}

async fn resolve_profile_token(target: &CameraPtzTarget) -> String {
    let Some(ref xaddr) = target.onvif_xaddr else {
        return "Profile_1".to_string();
    };
    if validate_probe_url(xaddr).is_err() {
        return "Profile_1".to_string();
    }
    let media_xaddr =
        match send_onvif_soap(xaddr, &target.username, &target.password, GET_SERVICES_BODY).await {
            Ok(xml) => parse_capabilities_or_services(&xml)
                .media_xaddr
                .map(|u| {
                    if let Ok(parsed) = url::Url::parse(xaddr)
                        && let Some(h) = parsed.host_str()
                    {
                        rewrite_uri_host(h, parsed.port(), &u)
                    } else {
                        u
                    }
                })
                .unwrap_or_else(|| xaddr.clone()),
            Err(_) => xaddr.clone(),
        };
    if let Ok(profiles_xml) = send_onvif_soap(
        &media_xaddr,
        &target.username,
        &target.password,
        GET_PROFILES_BODY,
    )
    .await
        && let Some(first) = parse_media_profiles(&profiles_xml).into_iter().next()
        && !first.token.is_empty()
    {
        return first.token;
    }
    "Profile_1".to_string()
}

pub fn parse_ptz_presets(xml: &str) -> Vec<PtzPresetDto> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut presets = Vec::new();
    let mut cur_token: Option<String> = None;
    let mut cur_name = String::new();
    let mut in_name = false;
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let local = String::from_utf8_lossy(e.local_name().as_ref()).to_string();
                if local.eq_ignore_ascii_case("Preset") {
                    let mut token = String::new();
                    for attr in e.attributes().flatten() {
                        if attr
                            .key
                            .local_name()
                            .as_ref()
                            .eq_ignore_ascii_case(b"token")
                            && let Ok(v) = attr.unescape_value()
                        {
                            token = v.trim().to_string();
                        }
                    }
                    cur_token = Some(token);
                    cur_name.clear();
                } else if cur_token.is_some() && local.eq_ignore_ascii_case("Name") {
                    in_name = true;
                }
            }
            Ok(Event::Text(e)) if in_name => {
                if let Ok(t) = e.unescape() {
                    cur_name.push_str(t.trim());
                }
            }
            Ok(Event::End(e)) => {
                let local = String::from_utf8_lossy(e.local_name().as_ref()).to_string();
                if local.eq_ignore_ascii_case("Name") {
                    in_name = false;
                } else if local.eq_ignore_ascii_case("Preset")
                    && let Some(token) = cur_token.take()
                    && !token.is_empty()
                {
                    let label = if cur_name.trim().is_empty() {
                        format!("Preset {token}")
                    } else {
                        cur_name.trim().to_string()
                    };
                    presets.push(PtzPresetDto { token, name: label });
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    presets
}

pub async fn ptz_continuous_move(
    state: &AppState,
    camera_id: i64,
    req: PtzMoveRequest,
) -> Result<(), AppError> {
    if !req.pan.is_finite() || !req.tilt.is_finite() || !req.zoom.is_finite() {
        return Err(AppError::BadRequest(
            "Giá trị pan/tilt/zoom không hợp lệ".into(),
        ));
    }
    let target = load_ptz_target(state, camera_id).await?;
    let profile_token = resolve_profile_token(&target).await;
    let pan = req.pan.clamp(-1.0, 1.0);
    let tilt = req.tilt.clamp(-1.0, 1.0);
    let zoom = req.zoom.clamp(-1.0, 1.0);
    let timeout_secs = req.timeout_secs.unwrap_or(PTZ_AUTO_STOP_SECS).clamp(1, 10);

    let token_esc = xml_escape(&profile_token);
    let body = format!(
        r#"<tptz:ContinuousMove xmlns:tptz="http://www.onvif.org/ver20/ptz/wsdl"><tptz:ProfileToken>{token_esc}</tptz:ProfileToken><tptz:Velocity><tt:PanTilt x="{pan:.3}" y="{tilt:.3}"/><tt:Zoom x="{zoom:.3}"/></tptz:Velocity><tptz:Timeout>PT{timeout_secs}S</tptz:Timeout></tptz:ContinuousMove>"#
    );
    send_onvif_soap(&target.ptz_xaddr, &target.username, &target.password, &body).await?;

    // Server-side safety auto-stop failsafe in case client disconnects before sending Stop
    let xaddr_c = target.ptz_xaddr;
    let user_c = target.username;
    let pass_c = target.password;
    let tok_c = token_esc;
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(timeout_secs)).await;
        let stop_body = format!(
            r#"<tptz:Stop xmlns:tptz="http://www.onvif.org/ver20/ptz/wsdl"><tptz:ProfileToken>{tok_c}</tptz:ProfileToken><tptz:PanTilt>true</tptz:PanTilt><tptz:Zoom>true</tptz:Zoom></tptz:Stop>"#
        );
        let _ = send_onvif_soap(&xaddr_c, &user_c, &pass_c, &stop_body).await;
    });

    Ok(())
}

pub async fn ptz_stop(
    state: &AppState,
    camera_id: i64,
    req: PtzStopRequest,
) -> Result<(), AppError> {
    let target = load_ptz_target(state, camera_id).await?;
    let profile_token = resolve_profile_token(&target).await;
    let pt = req.pan_tilt.unwrap_or(true);
    let zm = req.zoom.unwrap_or(true);
    let body = format!(
        r#"<tptz:Stop xmlns:tptz="http://www.onvif.org/ver20/ptz/wsdl"><tptz:ProfileToken>{}</tptz:ProfileToken><tptz:PanTilt>{pt}</tptz:PanTilt><tptz:Zoom>{zm}</tptz:Zoom></tptz:Stop>"#,
        xml_escape(&profile_token),
    );
    send_onvif_soap(&target.ptz_xaddr, &target.username, &target.password, &body).await?;
    Ok(())
}

pub async fn ptz_get_presets(
    state: &AppState,
    camera_id: i64,
) -> Result<Vec<PtzPresetDto>, AppError> {
    let target = load_ptz_target(state, camera_id).await?;
    let profile_token = resolve_profile_token(&target).await;
    let body = format!(
        r#"<tptz:GetPresets xmlns:tptz="http://www.onvif.org/ver20/ptz/wsdl"><tptz:ProfileToken>{}</tptz:ProfileToken></tptz:GetPresets>"#,
        xml_escape(&profile_token),
    );
    let resp =
        send_onvif_soap(&target.ptz_xaddr, &target.username, &target.password, &body).await?;
    Ok(parse_ptz_presets(&resp))
}

pub async fn ptz_set_preset(
    state: &AppState,
    actor: &AuthUser,
    camera_id: i64,
    req: PtzSavePresetRequest,
) -> Result<PtzPresetDto, AppError> {
    let name = req.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 32 {
        return Err(AppError::BadRequest(
            "Tên điểm nhớ Preset phải dài từ 1 đến 32 ký tự".into(),
        ));
    }
    let target = load_ptz_target(state, camera_id).await?;
    let profile_token = resolve_profile_token(&target).await;
    let body = format!(
        r#"<tptz:SetPreset xmlns:tptz="http://www.onvif.org/ver20/ptz/wsdl"><tptz:ProfileToken>{}</tptz:ProfileToken><tptz:PresetName>{}</tptz:PresetName></tptz:SetPreset>"#,
        xml_escape(&profile_token),
        xml_escape(&name),
    );
    let resp =
        send_onvif_soap(&target.ptz_xaddr, &target.username, &target.password, &body).await?;
    let token =
        crate::modules::discovery::onvif_soap_client::extract_first_tag_value(&resp, "PresetToken")
            .unwrap_or_else(|| name.clone());

    log_audit_event(
        &state.writer,
        Some(actor.user_id),
        &actor.username,
        "ptz",
        "ptz_preset_created",
        Some(camera_id.to_string()),
        &actor.client_ip,
        json!({ "token": token, "name": name }),
    );
    Ok(PtzPresetDto { token, name })
}

pub async fn ptz_goto_preset(
    state: &AppState,
    camera_id: i64,
    req: PtzGotoPresetRequest,
) -> Result<(), AppError> {
    let tok = req.preset_token.trim().to_string();
    if tok.is_empty() {
        return Err(AppError::BadRequest("Thiếu preset_token".into()));
    }
    let target = load_ptz_target(state, camera_id).await?;
    let profile_token = resolve_profile_token(&target).await;
    let body = format!(
        r#"<tptz:GotoPreset xmlns:tptz="http://www.onvif.org/ver20/ptz/wsdl"><tptz:ProfileToken>{}</tptz:ProfileToken><tptz:PresetToken>{}</tptz:PresetToken></tptz:GotoPreset>"#,
        xml_escape(&profile_token),
        xml_escape(&tok),
    );
    send_onvif_soap(&target.ptz_xaddr, &target.username, &target.password, &body).await?;
    Ok(())
}

pub async fn ptz_remove_preset(
    state: &AppState,
    actor: &AuthUser,
    camera_id: i64,
    preset_token: &str,
) -> Result<(), AppError> {
    let tok = preset_token.trim().to_string();
    if tok.is_empty() {
        return Err(AppError::BadRequest("Thiếu preset_token".into()));
    }
    let target = load_ptz_target(state, camera_id).await?;
    let profile_token = resolve_profile_token(&target).await;
    let body = format!(
        r#"<tptz:RemovePreset xmlns:tptz="http://www.onvif.org/ver20/ptz/wsdl"><tptz:ProfileToken>{}</tptz:ProfileToken><tptz:PresetToken>{}</tptz:PresetToken></tptz:RemovePreset>"#,
        xml_escape(&profile_token),
        xml_escape(&tok),
    );
    send_onvif_soap(&target.ptz_xaddr, &target.username, &target.password, &body).await?;
    log_audit_event(
        &state.writer,
        Some(actor.user_id),
        &actor.username,
        "ptz",
        "ptz_preset_deleted",
        Some(camera_id.to_string()),
        &actor.client_ip,
        json!({ "token": tok }),
    );
    Ok(())
}
