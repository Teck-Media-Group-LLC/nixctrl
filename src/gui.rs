use crate::api;
use crate::state::AppState;
use std::net::SocketAddr;
use std::sync::mpsc;
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop};
use tao::window::WindowBuilder;
use wry::WebViewBuilder;

pub fn run_desktop_app(host: String, port: u16) -> anyhow::Result<()> {
    let (tx, rx) = mpsc::channel::<Result<u16, String>>();
    let host_clone = host.clone();

    std::thread::spawn(move || {
        let rt = match tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(e) => {
                let _ = tx.send(Err(e.to_string()));
                return;
            }
        };

        rt.block_on(async move {
            let app_state = AppState::load_now();
            let router = api::build_router(app_state);
            let preferred: SocketAddr = format!("{}:{}", host_clone, port)
                .parse()
                .unwrap_or_else(|_| SocketAddr::from(([127, 0, 0, 1], 7879)));

            match tokio::net::TcpListener::bind(preferred).await {
                Ok(listener) => {
                    let bound_port = listener.local_addr().map(|a| a.port()).unwrap_or(port);
                    let _ = tx.send(Ok(bound_port));
                    let _ = axum::serve(listener, router).await;
                }
                Err(_) => {
                    let _ = tx.send(Ok(port));
                }
            }
        });
    });

    let active_port = match rx.recv() {
        Ok(Ok(p)) => p,
        Ok(Err(e)) => anyhow::bail!("Failed to start local server: {}", e),
        Err(e) => anyhow::bail!("Server startup channel closed: {}", e),
    };

    let url = format!("http://{}:{}/", host, active_port);

    let event_loop = EventLoop::new();
    let window = WindowBuilder::new()
        .with_title("NixCtrl")
        .with_inner_size(LogicalSize::new(1380.0, 860.0))
        .with_min_inner_size(LogicalSize::new(980.0, 620.0))
        .build(&event_loop)?;

    #[cfg(target_os = "linux")]
    let _webview = {
        use tao::platform::unix::WindowExtUnix;
        use wry::WebViewBuilderExtUnix;
        let vbox = window.default_vbox().expect("GTK default vbox");
        WebViewBuilder::new()
            .with_url(&url)
            .build_gtk(vbox)?
    };

    #[cfg(not(target_os = "linux"))]
    let _webview = WebViewBuilder::new().with_url(&url).build(&window)?;

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        if let Event::WindowEvent {
            event: WindowEvent::CloseRequested,
            ..
        } = event
        {
            *control_flow = ControlFlow::Exit;
        }
    });
}
