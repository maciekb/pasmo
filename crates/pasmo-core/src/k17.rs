mod lan;
mod serial;
mod tables;

pub(crate) use serial::SaveAck;

use crate::{Endpoint, Error, Link, Model, Route};

pub(super) fn normalize(route: Route, band: crate::Band) -> Result<crate::Band, Error> {
    match route {
        Route::Serial => serial::normalize(band),
        Route::Lan => lan::normalize(band),
        _ => Err(Error::Unsupported),
    }
}

pub(crate) async fn scan() -> Result<Vec<Endpoint>, Error> {
    serial::scan().await
}

pub(crate) async fn open(endpoint: &Endpoint) -> Result<Box<dyn Link>, Error> {
    if endpoint.model != Model::K17 {
        return Err(Error::Unsupported);
    }
    match endpoint.route {
        Route::Serial => serial::open(endpoint).await,
        Route::Lan => lan::open(endpoint).await,
        _ => Err(Error::Unsupported),
    }
}
