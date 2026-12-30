use super::*;

fn resp_bulk(value: &str) -> Vec<u8> {
    format!("${}\r\n{value}\r\n", value.len()).into_bytes()
}
fn resp_array(values: &[String]) -> Vec<u8> {
    let mut result = format!("*{}\r\n", values.len()).into_bytes();
    for value in values {
        result.extend(resp_bulk(value));
    }
    result
}
fn resp_length(line: &str, prefix: char) -> usize {
    line.strip_prefix(prefix)
        .expect("RESP header prefix")
        .trim()
        .parse()
        .expect("RESP header length")
}

async fn read_bulk(reader: &mut BufReader<TcpStream>) -> std::io::Result<String> {
    let mut line = String::new();
    reader.read_line(&mut line).await?;
    let len = resp_length(&line, '$');
    let mut bytes = vec![0; len + 2];
    reader.read_exact(&mut bytes).await?;
    assert!(bytes.ends_with(b"\r\n"));
    bytes.truncate(len);
    Ok(String::from_utf8(bytes).unwrap())
}

async fn read_command(reader: &mut BufReader<TcpStream>) -> std::io::Result<Option<Vec<String>>> {
    let mut line = String::new();
    if reader.read_line(&mut line).await? == 0 {
        return Ok(None);
    }
    let count = resp_length(&line, '*');
    let mut args = Vec::with_capacity(count);
    for _ in 0..count {
        args.push(read_bulk(reader).await?);
    }
    Ok(Some(args))
}
pub(super) struct ValkeyServer {
    pub(super) port: u16,
    task: JoinHandle<()>,
}
impl Drop for ValkeyServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl ValkeyServer {
    fn set_fixture_value(state: &mut FixtureState, args: &[String]) -> Vec<u8> {
        assert!(
            args[1].starts_with("briareus:v1:services:fixture:"),
            "unexpected Valkey key {}",
            args[1]
        );
        if args[1].contains(":lease:") {
            assert_eq!(&args[3..], ["EX", "20"]);
        } else {
            assert_eq!(&args[3..], ["EX", "60"]);
        }
        state.values.insert(args[1].clone(), args[2].clone());
        b"+OK\r\n".to_vec()
    }

    fn scan_fixture_values(state: &FixtureState, args: &[String]) -> Vec<u8> {
        let prefix = args[3].trim_end_matches('*');
        let matching: Vec<String> = state
            .values
            .keys()
            .filter(|key| key.starts_with(prefix))
            .cloned()
            .collect();
        let mut reply = b"*2\r\n$1\r\n0\r\n".to_vec();
        reply.extend(resp_array(&matching));
        reply
    }

    fn get_fixture_value(state: &mut FixtureState, args: &[String]) -> Vec<u8> {
        state.reads.push(args[1].clone());
        state
            .values
            .get(&args[1])
            .map_or_else(|| b"$-1\r\n".to_vec(), |value| resp_bulk(value))
    }

    fn delete_fixture_value(state: &mut FixtureState, args: &[String]) -> Vec<u8> {
        if state.values.remove(&args[1]).is_some() {
            b":1\r\n".to_vec()
        } else {
            b":0\r\n".to_vec()
        }
    }

    fn read_fixture_reply(state: &mut FixtureState, args: &[String]) -> Vec<u8> {
        match args {
            [op, _] if op == "GET" => Self::get_fixture_value(state, args),
            [op, _, start, end] if op == "GETRANGE" && start == "0" && end == "8192" => {
                Self::get_fixture_value(state, args)
            }
            _ => b"-ERR unexpected fixture command\r\n".to_vec(),
        }
    }

    fn authenticated_reply(state: &mut FixtureState, args: &[String]) -> Vec<u8> {
        match args.first().map(String::as_str).unwrap_or("") {
            "CLIENT" if args.get(1).map(String::as_str) == Some("SETINFO") => b"+OK\r\n".to_vec(),
            "SET" if args.len() >= 3 => Self::set_fixture_value(state, args),
            "DEL" if args.len() == 2 => Self::delete_fixture_value(state, args),
            "SCAN" if args.len() >= 4 => Self::scan_fixture_values(state, args),
            _ => Self::read_fixture_reply(state, args),
        }
    }

    fn fixture_reply(
        state: &mut FixtureState,
        args: &[String],
        authenticated: &mut bool,
    ) -> Vec<u8> {
        if args == ["AUTH", "default", TOKEN] {
            *authenticated = true;
            return b"+OK\r\n".to_vec();
        }
        if !*authenticated {
            return b"-NOAUTH\r\n".to_vec();
        }
        Self::authenticated_reply(state, args)
    }

    async fn serve_client(socket: tokio::net::TcpStream, shared: Arc<Mutex<FixtureState>>) {
        let mut reader = BufReader::new(socket);
        let mut authenticated = false;
        while let Ok(Some(args)) = read_command(&mut reader).await {
            let response = {
                let mut state = shared.lock().unwrap();
                Self::fixture_reply(&mut state, &args, &mut authenticated)
            };
            if reader.get_mut().write_all(&response).await.is_err() {
                break;
            }
        }
    }

    async fn serve_listener(listener: TcpListener, shared: Arc<Mutex<FixtureState>>) {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(Self::serve_client(socket, Arc::clone(&shared)));
        }
    }

    pub(super) async fn start(shared: Arc<Mutex<FixtureState>>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(Self::serve_listener(listener, shared));
        Self { port, task }
    }
}

#[derive(Clone)]
struct TelemetryState(Arc<Mutex<FixtureState>>);
fn capture_otel(
    shared: &Arc<Mutex<FixtureState>>,
    path: &str,
    headers: &HeaderMap,
    body: Bytes,
) -> Response {
    assert_eq!(
        headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok()),
        Some("Bearer fixture-otel-token"),
    );
    shared
        .lock()
        .unwrap()
        .otlp
        .entry(path.to_owned())
        .or_default()
        .push(body.to_vec());
    StatusCode::OK.into_response()
}

async fn telemetry_handler(
    State(TelemetryState(shared)): State<TelemetryState>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path = uri.path();
    if method == Method::POST && path.starts_with("/v1/") {
        return capture_otel(&shared, path, &headers, body);
    }
    shared.lock().unwrap().unexpected_http += 1;
    StatusCode::NOT_FOUND.into_response()
}
pub(super) struct TelemetryServer {
    pub(super) url: String,
    task: JoinHandle<()>,
}
impl Drop for TelemetryServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl TelemetryServer {
    pub(super) async fn start(shared: Arc<Mutex<FixtureState>>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .fallback(any(telemetry_handler))
            .with_state(TelemetryState(shared));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { url, task }
    }
}
