use std::{
    pin::Pin,
    task::{Context, Poll},
};

use bluer::rfcomm::{Profile, ProfileHandle, Role, Stream};
use futures_util::StreamExt;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use uuid::Uuid;

use super::{Io, model_for_name};
use crate::{Endpoint, Error, Route};

const SPP: Uuid = Uuid::from_u128(0x00001101_0000_1000_8000_00805f9b34fb);

fn map_error(error: bluer::Error) -> Error {
    use bluer::ErrorKind;
    match error.kind {
        ErrorKind::NotAuthorized
        | ErrorKind::NotPermitted
        | ErrorKind::AuthenticationFailed
        | ErrorKind::AuthenticationRejected => Error::Denied,
        ErrorKind::AuthenticationCanceled => Error::Cancelled,
        ErrorKind::AuthenticationTimeout => Error::Timeout,
        ErrorKind::NotReady => Error::NoAdapter,
        ErrorKind::NotFound | ErrorKind::DoesNotExist | ErrorKind::ConnectionAttemptFailed => {
            Error::Disconnected
        }
        ErrorKind::AlreadyExists | ErrorKind::AlreadyConnected | ErrorKind::InProgress => {
            Error::Busy
        }
        _ => Error::Unavailable,
    }
}

pub(super) async fn scan() -> Result<Vec<Endpoint>, Error> {
    let session = bluer::Session::new().await.map_err(|_| Error::NoAdapter)?;
    let adapters = session
        .adapter_names()
        .await
        .map_err(|_| Error::NoAdapter)?;
    if adapters.is_empty() {
        return Err(Error::NoAdapter);
    }
    let mut found = Vec::new();
    let mut powered = false;
    for name in adapters {
        let adapter = session.adapter(&name).map_err(map_error)?;
        if !adapter.is_powered().await.map_err(map_error)? {
            continue;
        }
        powered = true;
        for address in adapter.device_addresses().await.map_err(map_error)? {
            let device = adapter.device(address).map_err(map_error)?;
            if !device.is_paired().await.map_err(map_error)? {
                continue;
            }
            let Some(name) = device.name().await.map_err(map_error)? else {
                continue;
            };
            if let Some(model) = model_for_name(&name) {
                found.push(Endpoint {
                    id: format!("{}|{}", adapter.name(), address),
                    name,
                    model,
                    route: Route::Classic,
                });
            }
        }
    }
    if !powered {
        return Err(Error::NoAdapter);
    }
    Ok(found)
}

struct ProfileStream {
    stream: Stream,
    _profile: ProfileHandle,
    _session: bluer::Session,
}

impl AsyncRead for ProfileStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}
impl AsyncWrite for ProfileStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

pub(super) async fn open(endpoint: &Endpoint) -> Result<Box<dyn Io>, Error> {
    let (adapter_name, address) = endpoint.id.split_once('|').ok_or(Error::InvalidValue)?;
    let address = address.parse().map_err(|_| Error::InvalidValue)?;
    let session = bluer::Session::new().await.map_err(|_| Error::NoAdapter)?;
    let adapter = session
        .adapter(adapter_name)
        .map_err(|_| Error::NoAdapter)?;
    if !adapter.is_powered().await.map_err(|_| Error::NoAdapter)? {
        return Err(Error::NoAdapter);
    }
    let device = adapter.device(address).map_err(map_error)?;
    if !device.is_paired().await.map_err(map_error)? {
        return Err(Error::Denied);
    }
    let name = device
        .name()
        .await
        .map_err(map_error)?
        .ok_or(Error::Disconnected)?;
    if model_for_name(&name) != Some(endpoint.model) {
        return Err(Error::Stale);
    }
    let mut profile = session
        .register_profile(Profile {
            uuid: SPP,
            role: Some(Role::Client),
            require_authentication: Some(true),
            require_authorization: Some(false),
            auto_connect: Some(false),
            ..Default::default()
        })
        .await
        .map_err(map_error)?;
    let receive = async {
        while let Some(request) = profile.next().await {
            if request.device() == address {
                return request.accept().map_err(map_error);
            }
            request.reject(bluer::rfcomm::ReqError::Rejected);
        }
        Err(Error::Disconnected)
    };
    let (_, stream) = tokio::try_join!(
        async { device.connect_profile(&SPP).await.map_err(map_error) },
        receive
    )?;
    Ok(Box::new(ProfileStream {
        stream,
        _profile: profile,
        _session: session,
    }))
}
