//! WebSocket `gl_call`s. Sockets live in the web module; this side tracks which
//! VM opened which, so a VM can neither use nor leak another one's.

#[cfg(test)]
#[path = "web_socket_test.rs"]
mod tests;

use genvm_modules_interfaces::web as mi_web;

use super::*;

type Answer = std::result::Result<mi_web::RenderAnswer, GenericValue>;

/// Same shape as the web module's own errors
fn too_many_open() -> GenericValue {
    let limit = GenericValue::Number(top_limits::WEB_SOCKETS.into());
    GenericValue::Map(
        [
            (
                "causes".to_owned(),
                GenericValue::Array(vec!["WEBSOCKET_TOO_MANY_OPEN".to_owned().into()]),
            ),
            ("fatal".to_owned(), GenericValue::Bool(false)),
            (
                "ctx".to_owned(),
                GenericValue::Map([("limit".to_owned(), limit)].into()),
            ),
        ]
        .into(),
    )
}

/// Closes what a finished VM left open, so it does not count against the VMs after it
pub(crate) async fn close_all(
    supervisor: &rt::supervisor::Supervisor,
    sockets: std::collections::BTreeSet<u64>,
) {
    for socket in sockets {
        let message = mi_web::Message::WebSocketClose(mi_web::WebSocketClosePayload { socket });
        if let Err(e) = supervisor
            .modules
            .web
            .send::<mi_web::RenderAnswer, _>(message)
            .await
        {
            log_warn!(@operator, error:ah = &e; "closing leftover websockets");
            return;
        }
    }
}

impl ContextVFS<'_> {
    async fn call_web_socket(
        &mut self,
        message: mi_web::Message,
    ) -> Result<Answer, generated::types::Error> {
        self.context
            .data
            .supervisor
            .modules
            .web
            .send(message)
            .await
            .map_err(|e| generated::types::Error::trap(anyhow_to_wasmtime(e)))
    }

    fn place_answer(
        &mut self,
        answer: Answer,
    ) -> Result<generated::types::Fd, generated::types::Error> {
        self.place_content(vfs::FileContents::from(bytes::Bytes::from(encode_answer(
            answer,
        ))))
    }

    fn check_non_deterministic(&self) -> Result<(), generated::types::Error> {
        if self.context.data.conf.permissions.deterministic {
            return Err(generated::types::Errno::Forbidden.into());
        }
        Ok(())
    }

    fn check_owns_socket(&self, socket: u64) -> Result<(), generated::types::Error> {
        self.check_non_deterministic()?;
        if !self.context.data.web_sockets.contains(&socket) {
            return Err(generated::types::Errno::Inval.into());
        }
        Ok(())
    }

    pub(super) async fn gl_call_web_socket_connect(
        &mut self,
        payload: gl_call::web_iface::WebSocketConnectPayload,
    ) -> Result<generated::types::Fd, generated::types::Error> {
        self.check_non_deterministic()?;

        if self.context.data.web_sockets.len() >= top_limits::WEB_SOCKETS.into_int_comptime() {
            return self.place_answer(Err(too_many_open()));
        }

        let answer = self
            .call_web_socket(mi_web::Message::WebSocketConnect(
                mi_web::WebSocketConnectPayload {
                    url: payload.url,
                    headers: payload.headers,
                    protocols: payload.protocols,
                },
            ))
            .await?;
        if let Ok(mi_web::RenderAnswer::WebSocket(web_socket)) = &answer {
            self.context.data.web_sockets.insert(web_socket.socket);
        }
        self.place_answer(answer)
    }

    pub(super) async fn gl_call_web_socket_send(
        &mut self,
        payload: gl_call::web_iface::WebSocketSendPayload,
    ) -> Result<generated::types::Fd, generated::types::Error> {
        use gl_call::web_iface::WebSocketMessage;

        self.check_owns_socket(payload.socket)?;

        let message = match payload.message {
            WebSocketMessage::Text(text) => mi_web::WebSocketMessage::Text(text),
            WebSocketMessage::Binary(data) => mi_web::WebSocketMessage::Binary(data),
        };
        let answer = self
            .call_web_socket(mi_web::Message::WebSocketSend(
                mi_web::WebSocketSendPayload {
                    socket: payload.socket,
                    message,
                },
            ))
            .await?;
        self.place_answer(answer)
    }

    pub(super) async fn gl_call_web_socket_receive(
        &mut self,
        payload: gl_call::web_iface::WebSocketReceivePayload,
    ) -> Result<generated::types::Fd, generated::types::Error> {
        self.check_owns_socket(payload.socket)?;

        let size_limit =
            self.module_response_limit(top_limits::WEB_REQUEST_MIN_SPACE, "websocket receive")?;
        let answer = self
            .call_web_socket(mi_web::Message::WebSocketReceive(
                mi_web::WebSocketReceivePayload {
                    socket: payload.socket,
                    timeout_ms: payload.timeout_ms,
                },
                size_limit,
            ))
            .await?;
        self.place_answer(answer)
    }

    pub(super) async fn gl_call_web_socket_close(
        &mut self,
        payload: gl_call::web_iface::WebSocketClosePayload,
    ) -> Result<generated::types::Fd, generated::types::Error> {
        self.check_owns_socket(payload.socket)?;

        let answer = self
            .call_web_socket(mi_web::Message::WebSocketClose(
                mi_web::WebSocketClosePayload {
                    socket: payload.socket,
                },
            ))
            .await?;
        self.context.data.web_sockets.remove(&payload.socket);
        self.place_answer(answer)
    }
}
