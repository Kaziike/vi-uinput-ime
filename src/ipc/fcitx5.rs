use crate::input::grabber::RouterEvent;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;
use tracing::{debug, info};

pub fn parse_fcitx5_current_im(raw: &str) -> Option<String> {
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\'' || c == '"' {
            let quote = c;
            let mut val = String::new();
            for ch in chars.by_ref() {
                if ch == quote {
                    return Some(val);
                }
                val.push(ch);
            }
        }
    }
    None
}

pub fn is_fcitx5_allowing_vi_uinput(current_im: &str) -> bool {
    let im = current_im.trim();
    im == "keyboard-vi_uinput" || im.starts_with("keyboard-vi_uinput-")
}

pub async fn query_fcitx5_im() -> Option<String> {
    let output = Command::new("gdbus")
        .args([
            "call",
            "--session",
            "--dest",
            "org.fcitx.Fcitx5",
            "--object-path",
            "/controller",
            "--method",
            "org.fcitx.Fcitx.Controller1.CurrentInputMethod",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_fcitx5_current_im(&String::from_utf8_lossy(&output.stdout))
}

pub fn spawn_fcitx5_guard_if_running(router_tx: mpsc::UnboundedSender<RouterEvent>) {
    tokio::spawn(async move {
        let Some(initial_im) = query_fcitx5_im().await else {
            debug!("Fcitx5 not detected; skipping guard");
            return;
        };

        let mut last_im = initial_im.clone();
        let initial_active = is_fcitx5_allowing_vi_uinput(&initial_im);
        info!(
            "Detected Fcitx5 (IM='{}', vi_uinput={})",
            initial_im, initial_active
        );
        let _ = router_tx.send(RouterEvent::LayoutStateChanged {
            active: initial_active,
            layout_id: format!("fcitx5:{}", initial_im),
        });

        loop {
            let mut child = match Command::new("gdbus")
                .args(["monitor", "--session", "--dest", "org.fcitx.Fcitx5"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()
            {
                Ok(c) => c,
                Err(_) => return,
            };

            let mut fallback_tick = tokio::time::interval(Duration::from_millis(500));
            fallback_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

            if let Some(stdout) = child.stdout.take() {
                let mut lines = BufReader::new(stdout).lines();
                loop {
                    tokio::select! {
                        line_res = lines.next_line() => {
                            match line_res {
                                Ok(Some(line)) => debug!("Fcitx5 D-Bus event: {}", line.trim()),
                                _ => break,
                            }
                        }
                        _ = fallback_tick.tick() => {}
                    }

                    match query_fcitx5_im().await {
                        Some(im) => {
                            if im != last_im {
                                let active = is_fcitx5_allowing_vi_uinput(&im);
                                info!("Fcitx5 switched IM -> '{}' (vi_uinput={})", im, active);
                                last_im = im.clone();
                                let _ = router_tx.send(RouterEvent::LayoutStateChanged {
                                    active,
                                    layout_id: format!("fcitx5:{}", im),
                                });
                            }
                        }
                        None => {
                            debug!("Fcitx5 exited; stopping guard");
                            return;
                        }
                    }
                }
            }

            let _ = child.wait().await;
            tokio::time::sleep(Duration::from_secs(2)).await;
            if query_fcitx5_im().await.is_none() {
                return;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fcitx5_im_and_allows_only_keyboard_vi_uinput() {
        assert_eq!(
            parse_fcitx5_current_im("('keyboard-vi_uinput',)\n"),
            Some("keyboard-vi_uinput".to_string())
        );
        assert_eq!(
            parse_fcitx5_current_im("(\"bamboo\",)"),
            Some("bamboo".to_string())
        );
        assert!(is_fcitx5_allowing_vi_uinput("keyboard-vi_uinput"));
        assert!(is_fcitx5_allowing_vi_uinput("keyboard-vi_uinput-basic"));
        assert!(!is_fcitx5_allowing_vi_uinput("keyboard-us"));
        assert!(!is_fcitx5_allowing_vi_uinput("bamboo"));
        assert!(!is_fcitx5_allowing_vi_uinput("unikey"));
    }
}
