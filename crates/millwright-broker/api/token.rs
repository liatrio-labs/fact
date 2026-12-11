//! Vercel Function for `POST /token`.

use std::sync::Arc;

use http::Method;
use millwright_broker::live_broker_from_env;
use millwright_broker::server::{handle_token, method_not_allowed};
use vercel_runtime::{Error, Request, Response, ResponseBody, run, service_fn};

#[tokio::main]
async fn main() -> Result<(), Error> {
    let broker = Arc::new(live_broker_from_env()?);
    let service = service_fn(move |req: Request| {
        let broker = Arc::clone(&broker);
        async move {
            let response = if req.method() == Method::POST {
                handle_token(req, &broker).await
            } else {
                method_not_allowed()
            };
            Ok::<Response<ResponseBody>, Error>(response.map(ResponseBody::from))
        }
    });
    run(service).await
}
