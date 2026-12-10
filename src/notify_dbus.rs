// SPDX-License-Identifier: GPL-3.0-only

//! Best-effort desktop error notifications via D-Bus or XDG Portal.

use std::collections::HashMap;
use std::time::Duration;
use zbus::Variant;

const DBUS_NOTIFY_TIMEOUT: Duration = Duration::from_secs(3);

/// Send a transient desktop notification without failing if no notification service is present.
pub async fn notify_error(summary: &str, body: &str) {
    let Ok(Ok(conn)) = tokio::time::timeout(DBUS_NOTIFY_TIMEOUT, zbus::Connection::session()).await
    else {
        return;
    };

    if crate::runtime::in_flatpak() {
        let _ =
            tokio::time::timeout(DBUS_NOTIFY_TIMEOUT, send_portal_notification(&conn, summary, body))
                .await;
        return;
    }

    let fdo_ok = tokio::time::timeout(
        DBUS_NOTIFY_TIMEOUT,
        send_freedesktop_notification(&conn, summary, body),
    )
    .await
    .is_ok_and(|res| res.is_ok());

    if !fdo_ok {
        let _ =
            tokio::time::timeout(DBUS_NOTIFY_TIMEOUT, send_portal_notification(&conn, summary, body))
                .await;
    }
}

async fn send_freedesktop_notification(
    conn: &zbus::Connection,
    summary: &str,
    body: &str,
) -> zbus::Result<()> {
    let actions: Vec<&str> = Vec::new();
    let hints: HashMap<&str, Variant<'_>> = HashMap::new();
    conn.call_method(
        Some("org.freedesktop.Notifications"),
        "/org/freedesktop/Notifications",
        Some("org.freedesktop.Notifications"),
        "Notify",
        &(
            summary,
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
    let mut payload: HashMap<&str, Variant<'_>> = HashMap::new();
    payload.insert("title", Variant::from(summary));
    payload.insert("body", Variant::from(body));
    payload.insert("priority", Variant::from("normal"));
    payload.insert(
        "icon",
        Variant::from("io.github.dazerdz.CosmicExtAppletGsr-symbolic"),
    );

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
