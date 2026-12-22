use std::time::{Duration, Instant};

use async_compression::tokio::bufread::{
    BrotliEncoder, DeflateEncoder, GzipEncoder, ZlibEncoder, ZstdEncoder,
};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo};
use md5::Digest as _;
use pretty_assertions::assert_eq;
use tokio::io::AsyncReadExt as _;

use super::server::{Reply, Server, ok, reply, server_config};
use super::{Answers, Project, body_text, settings};
use crate::{ClientSettings, HttpError, ProxyChoice};

#[tokio::test]
async fn sends_exactly_what_is_written() {
    let server = Server::start(|_| ok("{\"done\":true}")).await;
    let project = Project::new();
    project.write("more.txt", "file {{x}}\n");
    let response = project
        .send(&format!(
            "@x = 1\n# a comment\nPOST {}\n    ?q=a b&u=http://x/ä&done=%20\nX-One: 1\nx-two: {{{{x}}}}\nContent-Type: application/json\n\n{{\"a\": {{{{x}}}}}}\n< more.txt\n",
            server.url("/path with space")
        ))
        .await;
    assert_eq!(response.status, 200);
    assert_eq!(body_text(&response).await, "{\"done\":true}");
    let received = server.received();
    assert_eq!(received.len(), 1);
    assert_eq!(
        received[0].head,
        format!(
            "POST /path%20with%20space?q=a%20b&u=http%3A%2F%2Fx%2F%C3%A4&done=%20 HTTP/1.1\r\n\
             Host: {}\r\n\
             X-One: 1\r\n\
             X-Two: 1\r\n\
             Content-Type: application/json\r\n\
             Content-Length: 16\r\n\
             User-Agent: test\r\n\
             Accept: */*\r\n\
             Accept-Encoding: gzip, deflate, br, zstd\r\n\r\n",
            server.address
        )
    );
    assert_eq!(received[0].text(), "{\"a\": 1}\nfile 1\n");
}

#[tokio::test]
async fn headers_of_the_file_replace_the_usual_ones() {
    let server = Server::start(|_| ok("")).await;
    let project = Project::new();
    project
        .send(&format!(
            "GET /only/path\nAccept: text/plain\nUser-Agent: mine\nAccept-Encoding: identity\nHost: {}\nContent-Length: 99\n",
            server.address
        ))
        .await;
    assert_eq!(
        server.received()[0].head,
        format!(
            "GET /only/path HTTP/1.1\r\nAccept: text/plain\r\nUser-Agent: mine\r\nAccept-Encoding: identity\r\nHost: {}\r\nContent-Length: 0\r\n\r\n",
            server.address
        )
    );
}

#[tokio::test]
async fn the_forms_of_a_body() {
    let server = Server::start(|_| ok("")).await;
    let project = Project::new();
    project.write("raw.bin", [0, 159, 146, 150, 13, 10]);
    project.write("latin.txt", [b'n', 0xe4, b'h', b'e', b'r']);
    project.write("upload.txt", "keep {{this}}\r\n");
    let url = server.url("/");
    let text = format!(
        "@name = a&b\n@this = no\n\
         ### file\nPOST {url}\n\n< raw.bin\n\
         ### charset\nPOST {url}\nContent-Type: text/plain; charset=ISO-8859-1\n\n<@latin1 latin.txt\n\
         ### unchanged charset\nPOST {url}\n\n<@latin1 latin.txt\n\
         ### form\nPOST {url}\nContent-Type: application/x-www-form-urlencoded\n\n\
         first = {{{{name}}}} &\n  second = one two+three%+four%&five% &\n  third = %41é\n\
         ### raw form\n# @no-auto-encoding\nPOST {url}?name=@$x/&q=%40\nContent-Type: application/x-www-form-urlencoded\n\na = é\n\
         ### multipart\nPOST {url}\nContent-Type: multipart/form-data; boundary=part\n\n\
         --part\nContent-Disposition: form-data; name=\"text\"\n\n{{{{name}}}}\n\
         --part\nContent-Disposition: form-data; name=\"file\"; filename=\"a.txt\"\n// a comment\n\n< upload.txt\n\
         --part\nContent-Disposition: form-data; name=\"inline\"\n\n< upload.txt\n--part--\n\
         ### empty\nPOST {url}\n"
    );
    let report = project.run(&text).await;
    for result in &report.results {
        assert!(result.response.is_ok(), "{result:?}");
    }
    let received = server.received();
    assert_eq!(received[0].body, [0, 159, 146, 150, 13, 10]);
    assert_eq!(received[1].body, [b'n', 0xe4, b'h', b'e', b'r']);
    assert_eq!(received[2].text(), "näher");
    assert_eq!(
        received[3].text(),
        "first=a%26b&second=one+two+three%2Bfour%26five%25&third=%41%C3%A9"
    );
    assert_eq!(received[4].path(), "/?name=@$x/&q=%40");
    assert_eq!(received[4].text(), "a = é");
    assert_eq!(
        received[5].text(),
        "--part\r\nContent-Disposition: form-data; name=\"text\"\r\n\r\na&b\r\n\
         --part\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.txt\"\r\n\r\nkeep {{this}}\r\n\r\n\
         --part\r\nContent-Disposition: form-data; name=\"inline\"\r\n\r\nkeep no\r\n\r\n\
         --part--\r\n"
    );
    assert_eq!(received[6].header("content-length"), Some("0"));
}

#[tokio::test]
async fn a_body_that_cannot_be_sent_is_explained() {
    let server = Server::start(|_| ok("")).await;
    let project = Project::new();
    let url = server.url("/");
    for (text, part) in [
        (format!("POST {url}\n\n< missing.txt\n"), "missing.txt"),
        (
            format!("POST {url}\nContent-Type: multipart/form-data\n\n--a\n"),
            "needs a boundary",
        ),
        (
            format!("POST {url}\nContent-Type: text/plain; charset=ISO-8859-2\n\n日本\n"),
            "can't hold",
        ),
        ("GET ftp://x.test/\n".to_string(), "ftp://"),
        ("GET /path\n".to_string(), "Host header"),
        ("GET http://x.test:99999/\n".to_string(), "99999"),
        ("GET http://x.test/ HTTP/3\n".to_string(), "HTTP/2"),
        (
            "RSOCKET com.example.Users.find\nHost: x.test\n\n1\n".to_string(),
            "RSocket",
        ),
        ("GET ws://x.test/\n".to_string(), "WEBSOCKET"),
        ("GET grpc://x.test/\n".to_string(), "GRPC"),
        ("WEBSOCKET ftp://x.test/\n".to_string(), "ws://"),
    ] {
        let error = project.send_error(&text).await.to_string();
        assert!(error.contains(part), "{error}");
    }
    assert!(server.received().is_empty());
}

#[tokio::test]
async fn reads_chunked_and_compressed_bodies() {
    async fn read(mut reader: impl tokio::io::AsyncRead + Unpin) -> Vec<u8> {
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).await.unwrap();
        bytes
    }
    let text = "a long text, a long text, a long text";
    let raw = text.as_bytes();
    let gzip = read(GzipEncoder::new(raw)).await;
    let both = read(BrotliEncoder::new(gzip.as_slice())).await;
    let bodies = [
        ("/gzip", "gzip", gzip),
        ("/zlib", "deflate", read(ZlibEncoder::new(raw)).await),
        ("/deflate", "Deflate", read(DeflateEncoder::new(raw)).await),
        ("/br", "br", read(BrotliEncoder::new(raw)).await),
        ("/zstd", "zstd", read(ZstdEncoder::new(raw)).await),
        ("/both", "gzip, br", both),
        ("/empty", "gzip", Vec::new()),
    ];
    let paths: Vec<_> = bodies.iter().map(|(path, ..)| *path).collect();
    let server = Server::start(move |received| {
        let (_, encoding, body) = bodies
            .iter()
            .find(|(path, ..)| *path == received.path())
            .unwrap();
        let mut bytes = format!(
            "HTTP/1.1 200 OK\r\nContent-Encoding: {encoding}\r\nTransfer-Encoding: chunked\r\n\r\n"
        )
        .into_bytes();
        for chunk in body.chunks(7) {
            bytes.extend(format!("{:x}\r\n", chunk.len()).into_bytes());
            bytes.extend_from_slice(chunk);
            bytes.extend_from_slice(b"\r\n");
        }
        bytes.extend_from_slice(b"0\r\nX-Trailer: 1\r\n\r\n");
        Reply::Bytes(bytes)
    })
    .await;
    let project = Project::new();
    for path in paths {
        let response = project.send(&format!("GET {}\n", server.url(path))).await;
        assert_eq!(response.body_error, None, "{path}");
        let expected = if path == "/empty" { "" } else { text };
        assert_eq!(body_text(&response).await, expected, "{path}");
    }
}

#[tokio::test]
async fn a_broken_body_keeps_what_came() {
    let server = Server::start(|received| match received.path() {
        "/short" => "HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nabc".to_string(),
        "/gzip" => reply("200 OK", "Content-Encoding: gzip\r\n", "not compressed"),
        "/unknown" => reply("200 OK", "Content-Encoding: wavelet\r\n", "raw"),
        "/nonsense" => "hello, I am not HTTP\r\n\r\n".to_string(),
        _ => String::new(),
    })
    .await;
    let project = Project::new();
    let short = project
        .run_one(&format!("GET {}\n", server.url("/short")))
        .await;
    assert!(short.has_failed());
    let response = short.response.unwrap();
    assert_eq!(body_text(&response).await, "abc");
    assert_eq!(
        response.body_error.as_deref(),
        Some("The server closed the connection before the body was complete.")
    );
    let response = project
        .send(&format!("GET {}\n", server.url("/gzip")))
        .await;
    assert!(response.body_error.is_some());
    let response = project
        .send(&format!("GET {}\n", server.url("/unknown")))
        .await;
    assert_eq!(body_text(&response).await, "raw");
    assert!(response.body_error.as_deref().unwrap().contains("wavelet"));
    for path in ["/nonsense", "/closed"] {
        let error = project
            .send_error(&format!("GET {}\n", server.url(path)))
            .await;
        assert!(matches!(error, HttpError::Connection { .. }), "{error}");
    }
}

#[tokio::test]
async fn waits_for_a_slow_server_as_long_as_data_comes() {
    let server = Server::start(|received| match received.path() {
        "/slow" => Reply::Slowly(
            Duration::from_millis(150),
            vec![
                b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\n".to_vec(),
                b"a".to_vec(),
                b"b".to_vec(),
                b"c".to_vec(),
                b"d".to_vec(),
            ],
        ),
        "/stops" => Reply::Slowly(
            Duration::from_millis(900),
            vec![
                b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\na".to_vec(),
                b"bcd".to_vec(),
            ],
        ),
        _ => Reply::Silence,
    })
    .await;
    let project = Project::new();
    let response = project
        .send(&format!("# @timeout 600 ms\nGET {}\n", server.url("/slow")))
        .await;
    assert_eq!(body_text(&response).await, "abcd");
    assert!(response.timing().total >= Duration::from_millis(600));
    assert!(response.timing().wait.unwrap() >= Duration::from_millis(100));

    let response = project
        .send(&format!(
            "# @timeout 1100 ms\nGET {}\n",
            server.url("/stops")
        ))
        .await;
    assert_eq!(body_text(&response).await, "abcd");

    let started = Instant::now();
    let error = project
        .send_error(&format!(
            "# @timeout 200 ms\nGET {}\n",
            server.url("/silent")
        ))
        .await;
    assert!(matches!(error, HttpError::Timeout { .. }), "{error}");
    assert_eq!(
        error.to_string(),
        "Waiting for the response took longer than 200 ms."
    );
    assert!(started.elapsed() < Duration::from_secs(5));
    server.wait_for_given_up().await;
}

#[tokio::test]
async fn a_body_that_stops_coming_is_a_timeout() {
    let server = Server::start(|_| {
        Reply::Slowly(
            Duration::from_millis(100),
            vec![
                b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\na".to_vec(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                b"bcd".to_vec(),
            ],
        )
    })
    .await;
    let project = Project::new();
    let response = project
        .send(&format!("# @timeout 300 ms\nGET {}\n", server.url("/")))
        .await;
    assert_eq!(body_text(&response).await, "a");
    assert_eq!(
        response.body_error.as_deref(),
        Some("The server sent nothing for 300 ms.")
    );
}

#[tokio::test]
async fn dropping_the_run_closes_the_connection() {
    for head in ["", "HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nabc"] {
        let server = Server::start(move |_| {
            if head.is_empty() {
                Reply::Silence
            } else {
                let mut parts = vec![head.as_bytes().to_vec()];
                parts.extend(std::iter::repeat_n(b"x".to_vec(), 90));
                Reply::Slowly(Duration::from_millis(50), parts)
            }
        })
        .await;
        let project = Project::new();
        project.write("test.http", format!("GET {}\n", server.url("/")));
        let answers = Answers::default();
        let run = project.session.run(project.request("test.http"), &answers);
        tokio::time::timeout(Duration::from_millis(400), run)
            .await
            .unwrap_err();
        server.wait_for_given_up().await;
        assert!(project.log().is_empty());
    }
}

#[tokio::test]
async fn a_server_that_is_not_there() {
    let project = Project::new();
    let address = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap()
    };
    let error = project
        .send_error(&format!("GET http://{address}/\n"))
        .await;
    assert!(matches!(error, HttpError::Connect { .. }), "{error}");
}

#[tokio::test]
async fn a_large_body_lies_in_a_file() {
    let body = "0123456789".repeat(30_000);
    let server = Server::start({
        let body = body.clone();
        move |_| ok(&body)
    })
    .await;
    let project = Project::with(
        ClientSettings {
            memory_limit: 1000,
            ..settings()
        },
        None,
    );
    let response = project
        .send(&format!("GET {}\n\n>> out.txt\n", server.url("/")))
        .await;
    let file = response.body.file().unwrap().to_path_buf();
    assert_eq!(response.body.len(), 300_000);
    assert_eq!(body_text(&response).await, body);
    assert_eq!(&response.body.read(5).await.unwrap()[..], b"01234");
    assert_eq!(
        std::fs::read_to_string(project.root().join("out.txt")).unwrap(),
        body
    );
    let (_, saved) = project
        .history()
        .into_iter()
        .find(|(name, _)| name.ends_with(".200.txt"))
        .unwrap();
    assert_eq!(saved, body.as_bytes());
    drop(response);
    assert!(!file.exists());
}

#[tokio::test]
async fn each_redirect_keeps_or_changes_the_request() {
    let server = Server::start(|received| match received.path() {
        "/end" => ok("end"),
        path => {
            let status = path.trim_start_matches('/');
            reply(
                &format!("{status} Moved"),
                "Location: ../end#part\r\n",
                "moved",
            )
        }
    })
    .await;
    let project = Project::new();
    for (method, status, expected, has_body) in [
        ("POST", 301, "GET", false),
        ("POST", 302, "GET", false),
        ("PUT", 302, "PUT", true),
        ("PUT", 303, "GET", false),
        ("HEAD", 303, "HEAD", false),
        ("POST", 307, "POST", true),
        ("DELETE", 308, "DELETE", true),
    ] {
        let body = if has_body || method == "POST" || method == "PUT" {
            "\nbody\n"
        } else {
            ""
        };
        let before = server.received().len();
        let response = project
            .send(&format!(
                "{method} {}\nContent-Type: text/plain\nAuthorization: Bearer abc\n{body}",
                server.url(&format!("/{status}"))
            ))
            .await;
        let name = format!("{method} {status}");
        assert_eq!(response.status, 200, "{name}");
        assert_eq!(response.exchanges.len(), 2, "{name}");
        assert_eq!(response.exchanges[0].status, status, "{name}");
        assert_eq!(response.exchanges[1].url, server.url("/end"), "{name}");
        let received = &server.received()[before..];
        assert_eq!(received[1].method(), expected, "{name}");
        assert_eq!(received[1].path(), "/end", "{name}");
        assert_eq!(!received[1].body.is_empty(), has_body, "{name}");
        assert_eq!(
            received[1].header("content-type").is_some(),
            has_body || expected == "HEAD",
            "{name}"
        );
        assert_eq!(
            received[1].header("authorization"),
            Some("Bearer abc"),
            "{name}"
        );
    }

    let response = project
        .send(&format!("# @no-redirect\nGET {}\n", server.url("/302")))
        .await;
    assert_eq!(response.status, 302);
    assert_eq!(body_text(&response).await, "moved");
}

#[tokio::test]
async fn credentials_do_not_follow_to_another_host() {
    let other = Server::start(|_| ok("other")).await;
    let location = other.url("/there");
    let server =
        Server::start(move |_| reply("307 Moved", &format!("Location: {location}\r\n"), "")).await;
    let project = Project::new();
    project
        .send(&format!(
            "POST {}\nHost: {}\nAuthorization: Basic me secret\nCookie: own=1\nX-Other: stays\n\nbody\n",
            server.url("/"),
            server.address
        ))
        .await;
    let first = &server.received()[0];
    assert_eq!(first.header("authorization"), Some("Basic bWU6c2VjcmV0"));
    assert_eq!(first.header("cookie"), Some("own=1"));
    let second = &other.received()[0];
    assert_eq!(second.header("authorization"), None);
    assert_eq!(second.header("cookie"), None);
    assert_eq!(second.header("x-other"), Some("stays"));
    assert_eq!(
        second.header("host"),
        Some(other.address.to_string().as_str())
    );
    assert_eq!(second.text(), "body");
}

#[tokio::test]
async fn redirects_that_lead_nowhere() {
    let server = Server::start(|received| match received.path() {
        "/circle" => reply("302 Found", "Location: /circle\r\n", ""),
        "/mail" => reply("302 Found", "Location: mailto:a@b.test\r\n", ""),
        _ => reply("302 Found", "", "no location"),
    })
    .await;
    let project = Project::new();
    let error = project
        .send_error(&format!("GET {}\n", server.url("/circle")))
        .await;
    assert!(error.to_string().contains("20 redirects"), "{error}");
    assert_eq!(server.received().len(), 21);
    let error = project
        .send_error(&format!("GET {}\n", server.url("/mail")))
        .await;
    assert!(error.to_string().contains("mailto"), "{error}");
    let response = project
        .send(&format!("GET {}\n", server.url("/nothing")))
        .await;
    assert_eq!(response.status, 302);
}

#[tokio::test]
async fn answers_a_digest_challenge() {
    let hash = |text: String| format!("{:x}", md5::Md5::digest(text.as_bytes()));
    let server = Server::start(move |received| {
        let challenge = reply(
            "401 Unauthorized",
            "WWW-Authenticate: Digest realm=\"r\", nonce=\"n\", qop=\"auth\"\r\n",
            "",
        );
        let Some(header) = received.header("authorization") else {
            return challenge;
        };
        let field = |name: &str| {
            let start = header.find(&format!("{name}=")).unwrap() + name.len() + 1;
            header[start..]
                .split(',')
                .next()
                .unwrap()
                .trim_matches('"')
                .to_string()
        };
        assert_eq!(field("uri"), received.path());
        let expected = hash(format!(
            "{}:n:{}:{}:auth:{}",
            hash("me:r:secret".to_string()),
            field("nc"),
            field("cnonce"),
            hash(format!("{}:{}", received.method(), received.path()))
        ));
        if field("response") == expected {
            ok("welcome")
        } else {
            challenge
        }
    })
    .await;
    let project = Project::new();
    let response = project
        .send(&format!(
            "POST {}\nAuthorization: Digest me secret\n\nbody\n",
            server.url("/a?b=1")
        ))
        .await;
    assert_eq!(response.status, 200);
    assert_eq!(response.exchanges.len(), 2);
    assert_eq!(server.received()[1].text(), "body");

    let response = project
        .send(&format!(
            "GET {}\nAuthorization: Digest me wrong\n",
            server.url("/")
        ))
        .await;
    assert_eq!(response.status, 401);
    assert_eq!(server.received().len(), 4);
}

#[tokio::test]
async fn a_user_in_the_address_signs_in() {
    let server = Server::start(|_| ok("")).await;
    let project = Project::new();
    project
        .send(&format!("GET http://me:se%20cret@{}/\n", server.address))
        .await;
    assert_eq!(
        server.received()[0].header("authorization"),
        Some("Basic bWU6c2UgY3JldA==")
    );
    assert!(
        project
            .log()
            .starts_with(&format!("GET http://me:***@{}/\n", server.address))
    );
}

#[tokio::test]
async fn speaks_http_2_when_told_to() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                    .serve_connection(
                        TokioIo::new(stream),
                        service_fn(|request: hyper::Request<Incoming>| async move {
                            let names: Vec<_> = request
                                .headers()
                                .keys()
                                .map(|name| name.as_str().to_string())
                                .collect();
                            Ok::<_, std::convert::Infallible>(hyper::Response::new(format!(
                                "{} {} {}",
                                request.method(),
                                request.uri(),
                                names.join(",")
                            )))
                        }),
                    )
                    .await
                    .ok();
            });
        }
    });
    let project = Project::new();
    let response = project
        .send(&format!(
            "GET http://{address}/x?y=1 HTTP/2 (Prior Knowledge)\nConnection: keep-alive\nX-One: 1\n"
        ))
        .await;
    assert_eq!(response.version, http::Version::HTTP_2);
    assert_eq!(
        body_text(&response).await,
        format!("GET http://{address}/x?y=1 x-one,user-agent,accept,accept-encoding")
    );
    task.abort();
}

#[tokio::test]
async fn http_2_without_tls_falls_back_and_says_so() {
    let server = Server::start(|_| ok("")).await;
    let project = Project::new();
    let result = project
        .run_one(&format!("GET {} HTTP/2\n", server.url("/")))
        .await;
    assert_eq!(result.response.unwrap().version, http::Version::HTTP_11);
    assert_eq!(result.notes.len(), 1);
}

#[tokio::test]
async fn goes_through_a_proxy() {
    let plain = Server::start(|_| ok("from the proxy")).await;
    let project = Project::with(
        ClientSettings {
            proxy: ProxyChoice::Url(format!("http://me:secret@{}", plain.address)),
            ..settings()
        },
        None,
    );
    let response = project.send("GET http://example.test/a?b\n").await;
    assert_eq!(body_text(&response).await, "from the proxy");
    let received = &plain.received()[0];
    assert!(
        received
            .head
            .starts_with("GET http://example.test/a?b HTTP/1.1\r\nHost: example.test\r\n"),
        "{}",
        received.head
    );
    assert_eq!(
        received.header("proxy-authorization"),
        Some("Basic bWU6c2VjcmV0")
    );

    let tunnel = Server::start_proxy(
        super::server::tls_config(
            include_bytes!("../../test_data/other.pem"),
            include_bytes!("../../test_data/other.key"),
            false,
        ),
        |_| ok("through the tunnel"),
    )
    .await;
    project.session.set_settings(ClientSettings {
        proxy: ProxyChoice::Url(format!("http://{}", tunnel.address)),
        ..settings()
    });
    let response = project.send("GET https://other.test/secure\n").await;
    assert_eq!(body_text(&response).await, "through the tunnel");
    assert_eq!(tunnel.received()[0].path(), "other.test:443");
    assert_eq!(tunnel.received()[1].path(), "/secure");

    let refusing = Server::start(|_| reply("407 Proxy Authentication Required", "", "")).await;
    project.session.set_settings(ClientSettings {
        proxy: ProxyChoice::Url(format!("http://{}", refusing.address)),
        ..settings()
    });
    let error = project.send_error("GET https://other.test/\n").await;
    assert!(matches!(error, HttpError::Proxy { .. }), "{error}");
}

#[tokio::test]
async fn a_server_on_this_computer_is_asked_without_the_proxy() {
    let server = Server::start_tls(server_config(), |_| ok("direct")).await;
    let project = Project::with(
        ClientSettings {
            proxy: ProxyChoice::Url("http://proxy.invalid:1".to_string()),
            ..settings()
        },
        None,
    );
    let response = project.send(&format!("GET {}\n", server.url("/"))).await;
    assert_eq!(body_text(&response).await, "direct");
}
