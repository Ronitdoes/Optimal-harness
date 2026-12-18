use super::*;

pub async fn command(endpoint: &Endpoint, request: Request) -> Result<Frame> {
    exchange(&mut connect(endpoint).await?, request).await
}

#[cfg(windows)]
pub async fn stop(endpoint: &Endpoint) -> Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::{
        Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::Threading::WaitForSingleObject,
    };

    let mut client = match connect(endpoint).await {
        Ok(client) => client,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).context("Could not connect to the Optimal service"),
    };
    let process = transport::server_exit_handle(&client)?;
    let reply = time::timeout(
        Duration::from_secs(10),
        exchange(&mut client, Request::Shutdown),
    )
    .await??;
    ensure!(
        matches!(reply, Frame::Accepted),
        "The service did not acknowledge shutdown."
    );
    drop(client);
    tokio::task::spawn_blocking(move || {
        match unsafe { WaitForSingleObject(process.as_raw_handle(), 15_000) } {
            WAIT_OBJECT_0 => Ok(()),
            WAIT_TIMEOUT => bail!("The Optimal service is still shutting down."),
            _ => Err(io::Error::last_os_error()).context("Could not wait for the service to exit"),
        }
    })
    .await?
}

pub async fn exchange(
    connection: &mut (impl AsyncRead + AsyncWrite + Unpin),
    request: Request,
) -> Result<Frame> {
    wire::write(connection, request).await?;
    let answer = time::timeout(Duration::from_secs(150), wire::read(connection)).await??;
    match wire::version(answer)? {
        Frame::Error { message } => bail!("{message}"),
        answer => Ok(answer),
    }
}

pub async fn subscribe(endpoint: &Endpoint, key: SessionKey, after: i64) -> io::Result<Client> {
    let mut connection = connect(endpoint).await?;
    wire::write(&mut connection, Request::Subscribe { key, after }).await?;
    Ok(connection)
}

pub async fn connect(endpoint: &Endpoint) -> io::Result<Client> {
    for attempt in 0..5 {
        match endpoint.connect().await {
            Ok(client) => return Ok(client),
            Err(error)
                if attempt < 4
                    && (error.kind() == io::ErrorKind::WouldBlock
                        || error.raw_os_error() == Some(231)) =>
            {
                time::sleep(Duration::from_millis(20)).await
            }
            Err(error) => return Err(error),
        }
    }
    unreachable!("bounded connection retry")
}
