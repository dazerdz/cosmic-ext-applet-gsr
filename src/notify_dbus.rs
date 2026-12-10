// SPDX-License-Identifier: GPL-3.0-only

//! Best-effort desktop error notifications via D-Bus or XDG Portal.

use std::collections::HashMap;
use zbus::zvariant::Value;

/// Send a transient error notification without failing if no notification service is present.
pub async fn notify_error(summary: &str, body: &str) {
    let Ok(conn) = zbus::Connection::session().await else {
        return;
    };

    if crate::runtime::in_flatpak() {
        let _ = send_portal_notification(&conn, summary, body).await;
        return;
    }

    if send_freedesktop_notification(&conn, summary, body)
        .await
        .is_err()
    {
        let _ = send_portal_notification(&conn, summary, body).await;
    }
}

async fn send_freedesktop_notification(
    conn: &zbus::Connection,
    summary: &str,
    body: &str,
) -> zbus::Result<()> {
    let actions: Vec<&str> = Vec::new();
    let hints: HashMap<&str, Value<'_>> = HashMap::new();
    conn.call_method(
        Some("org.freedesktop.Notifications"),
        "/org/freedesktop/Notifications",
        Some("org.freedesktop.Notifications"),
        "Notify",
        &(
            "GPU Screen Recorder Applet",
            0u32,
            "io.github.dazerdz.CosmicExtAppletGsr-symbolic",
            summary,
            body,
            actions,
            hints,
            5000i32,
        ),
    )
    .await?;
    Ok(())
}

async fn send_portal_notification(
    conn: &zbus::Connection,
    summary: &str,
    body: &str,
) -> zbus::Result<()> {
    let mut payload: HashMap<&str, Value<'_>> = HashMap::new();
    payload.insert("title", Value::from(summary));
    payload.insert("body", Value::from(body));
    payload.insert("priority", Value::from("normal"));

    conn.call_method(
        Some("org.freedesktop.portal.Desktop"),
        "/org/freedesktop/portal/desktop",
        Some("org.freedesktop.portal.Notification"),
        "AddNotification",
        &("cosmic-ext-applet-gsr-error", payload),
    )
    .await?;
    Ok(())
}
