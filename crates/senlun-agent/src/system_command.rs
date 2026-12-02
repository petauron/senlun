//! Only fixed, locally selected programs. No shell, PATH search, arbitrary
//! executable, arguments, or Agent credentials ever reach a child process.

use std::{net::IpAddr, path::Path, process::Stdio, time::Duration};

use tokio::{io::AsyncReadExt, process::Command};

const MAX_OUTPUT_BYTES: usize = 16 * 1024;

pub enum SystemCommand {
    Ping(IpAddr),
    PeerPing(IpAddr),
    NvidiaMetrics,
    DetectVirt,
}

pub async fn run(command: SystemCommand, limit: Duration) -> Result<Vec<u8>, &'static str> {
    let peer_ping = matches!(&command, SystemCommand::PeerPing(_));
    let mut process = match command {
        SystemCommand::Ping(address) | SystemCommand::PeerPing(address) => {
            ping_command(address, peer_ping)?
        }
        SystemCommand::NvidiaMetrics => {
            let mut command = Command::new("/usr/bin/nvidia-smi");
            command.args([
                "--query-gpu=name,utilization.gpu,memory.total,memory.used,temperature.gpu",
                "--format=csv,noheader,nounits",
            ]);
            command
        }
        SystemCommand::DetectVirt => {
            let path = ["/usr/bin/systemd-detect-virt", "/bin/systemd-detect-virt"]
                .into_iter()
                .find(|path| Path::new(path).is_file())
                .ok_or("unavailable")?;
            Command::new(path)
        }
    };
    process
        .env_clear()
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(if peer_ping {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .kill_on_drop(true);
    let mut child = process.spawn().map_err(|_| "unavailable")?;
    let stdout = child.stdout.take().ok_or("unavailable")?;
    let stderr = child.stderr.take();
    let mut body = Vec::new();
    let mut diagnostics = Vec::new();
    let outcome = tokio::time::timeout(limit, async {
        let read_stdout = async {
            stdout
                .take((MAX_OUTPUT_BYTES + 1) as u64)
                .read_to_end(&mut body)
                .await
        };
        let read_stderr = async {
            if let Some(stderr) = stderr {
                stderr
                    .take((MAX_OUTPUT_BYTES + 1) as u64)
                    .read_to_end(&mut diagnostics)
                    .await?;
            }
            Ok::<(), std::io::Error>(())
        };
        tokio::try_join!(read_stdout, read_stderr).map_err(|_| "probe_failed")?;
        if body.len() > MAX_OUTPUT_BYTES || diagnostics.len() > MAX_OUTPUT_BYTES {
            return Err("response_too_large");
        }
        let status = child.wait().await.map_err(|_| "probe_failed")?;
        if !status.success() {
            return Err(if peer_ping {
                peer_ping_error(&body, &diagnostics)
            } else {
                "probe_failed"
            });
        }
        Ok(())
    })
    .await;
    match outcome {
        Ok(Ok(())) => Ok(body),
        Ok(Err(error)) => {
            let _ = child.kill().await;
            Err(error)
        }
        Err(_) => {
            let _ = child.kill().await;
            Err(if peer_ping {
                peer_ping_error(&body, &diagnostics)
            } else {
                "timeout"
            })
        }
    }
}

fn peer_ping_error(output: &[u8], diagnostics: &[u8]) -> &'static str {
    let diagnostics = String::from_utf8_lossy(diagnostics);
    if [
        "Operation not permitted",
        "Permission denied",
        "Network is unreachable",
        "Address family not supported",
        "Cannot assign requested address",
        "Can't assign requested address",
    ]
    .into_iter()
    .any(|reason| diagnostics.contains(reason))
    {
        return "unavailable";
    }
    let sent_without_reply = std::str::from_utf8(output).is_ok_and(|text| {
        text.lines().any(|line| {
            line.starts_with("1 packets transmitted, 0 received,")
                || line.starts_with("1 packets transmitted, 0 packets received,")
        })
    });
    if sent_without_reply {
        "timeout"
    } else {
        "probe_failed"
    }
}

fn ping_command(address: IpAddr, peer_ping: bool) -> Result<Command, &'static str> {
    #[cfg(target_os = "linux")]
    let paths = ["/usr/bin/ping", "/bin/ping"];
    #[cfg(target_os = "macos")]
    let paths = if address.is_ipv6() {
        ["/sbin/ping6", "/usr/sbin/ping6"]
    } else {
        ["/sbin/ping", "/usr/sbin/ping"]
    };
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let paths: [&str; 0] = [];

    let path = paths
        .into_iter()
        .find(|path| Path::new(path).is_file())
        .ok_or("unavailable")?;
    let mut command = Command::new(path);
    #[cfg(target_os = "linux")]
    command.arg(if address.is_ipv6() { "-6" } else { "-4" });
    if peer_ping {
        // Let ping print its packet counts before the outer watchdog fires.
        #[cfg(target_os = "linux")]
        command.args(["-w", "2"]);
        #[cfg(target_os = "macos")]
        command.args([if address.is_ipv6() { "-X" } else { "-t" }, "2"]);
    }
    // Address is an IpAddr, never raw Service-provided text or an option.
    command
        .args(["-n", "-c", "1", "-s", "16"])
        .arg(address.to_string());
    Ok(command)
}

#[cfg(test)]
mod tests {
    use super::peer_ping_error;

    #[test]
    fn peer_loss_requires_a_transmission_and_no_reply() {
        for summary in [
            b"1 packets transmitted, 0 received, 100% packet loss".as_slice(),
            b"1 packets transmitted, 0 packets received, 100.0% packet loss",
        ] {
            assert_eq!(peer_ping_error(summary, b""), "timeout");
            assert_eq!(
                peer_ping_error(summary, b"ping: sendto: Network is unreachable"),
                "unavailable"
            );
        }
        assert_eq!(peer_ping_error(b"", b""), "probe_failed");
        assert_eq!(
            peer_ping_error(b"", b"ping: socket: Operation not permitted"),
            "unavailable"
        );
    }
}
