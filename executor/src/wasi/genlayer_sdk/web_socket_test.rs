use super::super::tests::{errno, gl_call_wire, EmissionTestContext};
use super::*;
use gl_call::web_iface;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

/// Stands in for the web module: hands out socket ids and records every request
struct FakeModule {
    requests: tokio::sync::mpsc::UnboundedReceiver<mi_web::Message>,
}

impl FakeModule {
    async fn attach(test: &EmissionTestContext) -> Self {
        let (executor, mut module) = tokio::io::duplex(4096);
        test.context
            .data
            .supervisor
            .modules
            .web
            .set_stream(Box::new(executor))
            .await;
        let (sender, requests) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut last_id = 0;
            while let Ok(len) = module.read_u32().await {
                let mut data = vec![0; len as usize];
                module.read_exact(&mut data).await.unwrap();
                let message: mi_web::Message = calldata::decode_obj(&data).unwrap();
                let answer = match &message {
                    mi_web::Message::WebSocketConnect(_) => {
                        last_id += 1;
                        mi_web::RenderAnswer::WebSocket(mi_web::WebSocket {
                            socket: last_id,
                            protocol: None,
                        })
                    }
                    mi_web::Message::WebSocketReceive(..) => {
                        mi_web::RenderAnswer::WebSocketMessage(mi_web::WebSocketMessage::Text(
                            "hi".to_owned(),
                        ))
                    }
                    _ => mi_web::RenderAnswer::Done,
                };
                sender.send(message).unwrap();
                let answer = calldata::encode_obj(&genvm_modules_interfaces::Result::Ok(answer));
                module.write_u32(answer.len() as u32).await.unwrap();
                module.write_all(&answer).await.unwrap();
            }
        });
        Self { requests }
    }

    fn received(&mut self) -> Vec<mi_web::Message> {
        std::iter::from_fn(|| self.requests.try_recv().ok()).collect()
    }

    fn closed(&mut self) -> Vec<u64> {
        self.received()
            .into_iter()
            .filter_map(|message| match message {
                mi_web::Message::WebSocketClose(payload) => Some(payload.socket),
                _ => None,
            })
            .collect()
    }
}

fn nondet_context() -> EmissionTestContext {
    let mut test = EmissionTestContext::new(u32::MAX, 1);
    test.context.data.conf.permissions.deterministic = false;
    test
}

async fn call(
    test: &mut EmissionTestContext,
    message: gl_call::Message,
) -> Result<generated::types::Fd, generated::types::Error> {
    gl_call_wire(test, &calldata::encode_obj(&message)).await
}

fn connect() -> gl_call::Message {
    gl_call::Message::WebSocketConnect(web_iface::WebSocketConnectPayload {
        url: "wss://example.com".to_owned(),
        headers: Default::default(),
        protocols: Vec::new(),
    })
}

fn send(socket: u64) -> gl_call::Message {
    gl_call::Message::WebSocketSend(web_iface::WebSocketSendPayload {
        socket,
        message: web_iface::WebSocketMessage::Binary(vec![1]),
    })
}

fn receive(socket: u64) -> gl_call::Message {
    gl_call::Message::WebSocketReceive(web_iface::WebSocketReceivePayload {
        socket,
        timeout_ms: 1,
    })
}

fn close(socket: u64) -> gl_call::Message {
    gl_call::Message::WebSocketClose(web_iface::WebSocketClosePayload { socket })
}

#[tokio::test]
async fn deterministic_mode_is_forbidden() {
    let mut test = EmissionTestContext::new(u32::MAX, 1);
    let mut module = FakeModule::attach(&test).await;
    for message in [connect(), send(1), receive(1), close(1)] {
        let err = call(&mut test, message).await.unwrap_err();
        assert_eq!(errno(err), generated::types::Errno::Forbidden);
    }
    assert!(module.requests.try_recv().is_err());
}

#[tokio::test]
async fn socket_of_another_vm_is_rejected() {
    let mut test = nondet_context();
    let mut module = FakeModule::attach(&test).await;
    for message in [send(1), receive(1), close(1)] {
        let err = call(&mut test, message).await.unwrap_err();
        assert_eq!(errno(err), generated::types::Errno::Inval);
    }
    assert!(module.requests.try_recv().is_err());
}

#[tokio::test]
async fn sockets_of_a_vm_are_limited_until_closed() {
    let limit = top_limits::WEB_SOCKETS as usize;
    let mut test = nondet_context();
    let mut module = FakeModule::attach(&test).await;
    for _ in 0..limit {
        call(&mut test, connect()).await.unwrap();
    }
    assert_eq!(module.received().len(), limit);

    call(&mut test, connect()).await.unwrap();
    assert!(module.received().is_empty());

    call(&mut test, close(1)).await.unwrap();
    call(&mut test, connect()).await.unwrap();
    assert_eq!(module.received().len(), 2);
}

#[tokio::test]
async fn vm_end_closes_only_what_was_left_open() {
    let mut test = nondet_context();
    let mut module = FakeModule::attach(&test).await;
    for _ in 0..3 {
        call(&mut test, connect()).await.unwrap();
    }
    call(&mut test, send(1)).await.unwrap();
    call(&mut test, receive(1)).await.unwrap();
    call(&mut test, close(2)).await.unwrap();
    assert_eq!(module.closed(), [2]);

    let err = call(&mut test, send(2)).await.unwrap_err();
    assert_eq!(errno(err), generated::types::Errno::Inval);

    let left = std::mem::take(&mut test.context.data.web_sockets);
    close_all(&test.context.data.supervisor, left).await;
    assert_eq!(module.closed(), [1, 3]);
}
