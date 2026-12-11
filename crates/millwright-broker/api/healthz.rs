//! Vercel Function for `GET /healthz`.

use http::Method;
use millwright_broker::server::{handle_healthz, method_not_allowed};
use vercel_runtime::{Error, Request, Response, ResponseBody, run, service_fn};

#[tokio::main]
async fn main() -> Result<(), Error> {
    let service = service_fn(handler);
    run(service).await
}

async fn handler(req: Request) -> Result<Response<ResponseBody>, Error> {
    let response = if req.method() == Method::GET {
        handle_healthz()
    } else {
        method_not_allowed()
    };
    Ok(response.map(ResponseBody::from))
}
