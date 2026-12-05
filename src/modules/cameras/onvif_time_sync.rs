use crate::modules::discovery::onvif_soap_client::send_onvif_soap;
use crate::utils::api_response::AppError;
use crate::utils::time_formatter::{unix_now_secs, utc_components};

/// Builds the ONVIF `tds:SetSystemDateAndTime` UTC SOAP body from a Unix timestamp in seconds.
pub fn build_set_system_date_and_time_body(unix_secs: i64) -> String {
    let (year, month, day, hour, minute, second, _) = utc_components(unix_secs);
    format!(
        "<tds:SetSystemDateAndTime>\
            <tds:DateTimeType>Manual</tds:DateTimeType>\
            <tds:DaylightSavings>false</tds:DaylightSavings>\
            <tds:TimeZone><tt:TZ>UTC0</tt:TZ></tds:TimeZone>\
            <tds:UTCDateTime>\
                <tt:Time>\
                    <tt:Hour>{hour}</tt:Hour>\
                    <tt:Minute>{minute}</tt:Minute>\
                    <tt:Second>{second}</tt:Second>\
                </tt:Time>\
                <tt:Date>\
                    <tt:Year>{year}</tt:Year>\
                    <tt:Month>{month}</tt:Month>\
                    <tt:Day>{day}</tt:Day>\
                </tt:Date>\
            </tds:UTCDateTime>\
        </tds:SetSystemDateAndTime>"
    )
}

/// Synchronizes host UTC time onto a camera using ONVIF `SetSystemDateAndTime`.
pub async fn sync_camera_time_onvif(
    onvif_xaddr: &str,
    username: &str,
    password: &str,
) -> Result<i64, AppError> {
    let now_secs = unix_now_secs();
    let body = build_set_system_date_and_time_body(now_secs);
    send_onvif_soap(onvif_xaddr, username, password, &body).await?;
    Ok(now_secs * 1_000)
}
