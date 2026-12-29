#![forbid(unsafe_code)]

pub mod conn;
pub mod internal;
pub mod server;

pub use conn::ClientConn;
pub use server::{Server, SslConfig, server_config_from_pem};

#[cfg(test)]
mod tests {
    use super::{Server, server_config_from_pem};
    use crate::conn::{IoAdapter, is_ssl_request};
    use crate::internal::packetio::{
        PacketIO, read_lenenc, write_lenenc, write_lenenc_str, write_null_str,
    };
    use sealdb_parser::mysql::{
        CLIENT_DEPRECATE_EOF, CLIENT_MULTI_RESULTS, CLIENT_MULTI_STATEMENTS, CLIENT_PLUGIN_AUTH,
        CLIENT_PROTOCOL_41, CLIENT_SECURE_CONNECTION, CLIENT_SSL, COM_PING, COM_QUERY, COM_QUIT,
        COM_STMT_CLOSE, COM_STMT_EXECUTE, COM_STMT_PREPARE, ERR_HEADER, OK_HEADER,
        SERVER_MORE_RESULTS_EXISTS, TYPE_LONGLONG,
    };
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::sync::Arc;
    use std::thread;
    use std::time::Duration;

    struct TestClient {
        pkt: PacketIO,
    }

    impl TestClient {
        fn connect(addr: std::net::SocketAddr) -> Self {
            let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
            Self {
                pkt: PacketIO::new(stream),
            }
        }

        fn handshake(&mut self) {
            let hello = self.pkt.read_packet().unwrap();
            assert_eq!(hello[0], 10);
            self.handshake_from_hello_done();
        }

        fn handshake_from_hello_done(&mut self) {
            let mut resp = Vec::new();
            let cap = CLIENT_PROTOCOL_41
                | CLIENT_SECURE_CONNECTION
                | CLIENT_PLUGIN_AUTH
                | CLIENT_DEPRECATE_EOF;
            resp.extend_from_slice(&cap.to_le_bytes());
            resp.extend_from_slice(&0x1000000u32.to_le_bytes());
            resp.push(45);
            resp.extend_from_slice(&[0u8; 23]);
            write_null_str(&mut resp, "root");
            resp.push(0);
            self.pkt.write_packet(&resp).unwrap();
            let ok = self.pkt.read_packet().unwrap();
            assert_eq!(ok[0], OK_HEADER);
        }

        fn query(&mut self, sql: &str) -> Result<Vec<Vec<String>>, String> {
            self.pkt.reset_sequence();
            let mut payload = vec![COM_QUERY];
            payload.extend_from_slice(sql.as_bytes());
            self.pkt.write_packet(&payload).unwrap();
            let first = self.pkt.read_packet().unwrap();
            if first.first() == Some(&ERR_HEADER) {
                return Err(String::from_utf8_lossy(&first[9..]).into_owned());
            }
            if first.first() == Some(&OK_HEADER) {
                return Ok(Vec::new());
            }
            let mut i = 0;
            let cols = read_lenenc(&first, &mut i).unwrap() as usize;
            for _ in 0..cols {
                let _ = self.pkt.read_packet().unwrap();
            }
            let mut rows = Vec::new();
            loop {
                let pkt = self.pkt.read_packet().unwrap();
                if pkt.first() == Some(&OK_HEADER) || pkt.first() == Some(&ERR_HEADER) {
                    if pkt.first() == Some(&ERR_HEADER) {
                        return Err(String::from_utf8_lossy(&pkt[9..]).into_owned());
                    }
                    break;
                }
                let mut off = 0;
                let mut row = Vec::new();
                for _ in 0..cols {
                    let n = read_lenenc(&pkt, &mut off).unwrap() as usize;
                    row.push(String::from_utf8_lossy(&pkt[off..off + n]).into_owned());
                    off += n;
                }
                rows.push(row);
            }
            Ok(rows)
        }

        fn ping(&mut self) {
            self.pkt.reset_sequence();
            self.pkt.write_packet(&[COM_PING]).unwrap();
            let ok = self.pkt.read_packet().unwrap();
            assert_eq!(ok[0], OK_HEADER);
        }

        fn quit(&mut self) {
            self.pkt.reset_sequence();
            let _ = self.pkt.write_packet(&[COM_QUIT]);
        }
    }

    fn start_server() -> std::net::SocketAddr {
        let server = Server::bind("127.0.0.1:0").unwrap();
        let addr = server.local_addr().unwrap();
        thread::spawn(move || {
            let _ = server.serve();
        });
        addr
    }

    fn start_tls_server() -> (std::net::SocketAddr, rcgen::Certificate) {
        let certified = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let cert_pem = certified.cert.pem();
        let key_pem = certified.key_pair.serialize_pem();
        let tls = server_config_from_pem(cert_pem.as_bytes(), key_pem.as_bytes()).unwrap();
        let server = Server::bind("127.0.0.1:0").unwrap().with_tls(tls);
        let addr = server.local_addr().unwrap();
        // Keep certificate for client trust store.
        let cert = certified.cert;
        thread::spawn(move || {
            let _ = server.serve();
        });
        (addr, cert)
    }

    #[test]
    fn test_com_query() {
        let addr = start_server();
        let mut client = TestClient::connect(addr);
        client.handshake();
        let rows = client.query("SELECT 1").unwrap();
        assert_eq!(rows, vec![vec!["1".to_string()]]);
        assert!(client.query("CREATE DATABASE db1").unwrap().is_empty());
        assert!(
            client
                .query("CREATE TABLE db1.t (id INT, name VARCHAR(20))")
                .unwrap()
                .is_empty()
        );
        assert!(
            client
                .query("INSERT INTO db1.t VALUES (1, 'a')")
                .unwrap()
                .is_empty()
        );
        let selected = client.query("SELECT * FROM db1.t").unwrap();
        assert_eq!(selected, vec![vec!["1".to_string(), "a".to_string()]]);
        let err = client.query("SELECT * FROM db1.missing").unwrap_err();
        assert!(err.contains("exist") || err.contains("Table"));
        client.ping();
        client.quit();
    }

    #[test]
    fn test_ssl_request_detect() {
        let mut req = Vec::new();
        let cap = CLIENT_PROTOCOL_41 | CLIENT_SSL | CLIENT_SECURE_CONNECTION;
        req.extend_from_slice(&cap.to_le_bytes());
        req.extend_from_slice(&0x1000000u32.to_le_bytes());
        req.push(45);
        req.extend_from_slice(&[0u8; 23]);
        assert_eq!(req.len(), 32);
        assert!(is_ssl_request(&req));
        assert!(!is_ssl_request(&req[..31]));
        req.extend_from_slice(b"root\0");
        assert!(!is_ssl_request(&req));
    }

    #[test]
    fn test_ssl_capability_advertised() {
        let (addr, _cert) = start_tls_server();
        let mut client = TestClient::connect(addr);
        let hello = client.pkt.read_packet().unwrap();
        assert_eq!(hello[0], 10);
        let mut i = 1;
        while i < hello.len() && hello[i] != 0 {
            i += 1;
        }
        i += 1; // null
        i += 4; // connection id
        i += 8; // salt part1
        i += 1; // filler
        let cap_lo = u16::from_le_bytes([hello[i], hello[i + 1]]);
        i += 2;
        i += 1; // charset
        i += 2; // status
        let cap_hi = u16::from_le_bytes([hello[i], hello[i + 1]]);
        let cap = u32::from(cap_lo) | (u32::from(cap_hi) << 16);
        assert_ne!(cap & CLIENT_SSL, 0, "server should advertise CLIENT_SSL");
        let mut resp = Vec::new();
        let client_cap = CLIENT_PROTOCOL_41
            | CLIENT_SECURE_CONNECTION
            | CLIENT_PLUGIN_AUTH
            | CLIENT_DEPRECATE_EOF;
        resp.extend_from_slice(&client_cap.to_le_bytes());
        resp.extend_from_slice(&0x1000000u32.to_le_bytes());
        resp.push(45);
        resp.extend_from_slice(&[0u8; 23]);
        write_null_str(&mut resp, "root");
        resp.push(0);
        client.pkt.write_packet(&resp).unwrap();
        let ok = client.pkt.read_packet().unwrap();
        assert_eq!(ok[0], OK_HEADER);
        let rows = client.query("SELECT 1").unwrap();
        assert_eq!(rows, vec![vec!["1".to_string()]]);
        client.quit();
    }

    #[test]
    fn test_ssl_request_without_cert_errors() {
        let addr = start_server();
        let mut client = TestClient::connect(addr);
        let hello = client.pkt.read_packet().unwrap();
        assert_eq!(hello[0], 10);
        let mut req = Vec::new();
        let cap = CLIENT_PROTOCOL_41 | CLIENT_SSL | CLIENT_SECURE_CONNECTION;
        req.extend_from_slice(&cap.to_le_bytes());
        req.extend_from_slice(&0x1000000u32.to_le_bytes());
        req.push(45);
        req.extend_from_slice(&[0u8; 23]);
        client.pkt.write_packet(&req).unwrap();
        let next = client.pkt.read_packet();
        assert!(next.is_err() || next.unwrap().first() == Some(&ERR_HEADER));
    }

    #[test]
    fn test_ssl_upgrade_roundtrip() {
        let (addr, cert) = start_tls_server();
        let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
        let mut pkt = PacketIO::new(stream);
        let hello = pkt.read_packet().unwrap();
        assert_eq!(hello[0], 10);

        let mut req = Vec::new();
        let cap = CLIENT_PROTOCOL_41
            | CLIENT_SSL
            | CLIENT_SECURE_CONNECTION
            | CLIENT_PLUGIN_AUTH
            | CLIENT_DEPRECATE_EOF;
        req.extend_from_slice(&cap.to_le_bytes());
        req.extend_from_slice(&0x1000000u32.to_le_bytes());
        req.push(45);
        req.extend_from_slice(&[0u8; 23]);
        pkt.write_packet(&req).unwrap();

        let plain = pkt.take_stream();
        let sequence = pkt.sequence();
        let mut root = rustls::RootCertStore::empty();
        root.add(cert.der().clone()).unwrap();
        let client_config = rustls::ClientConfig::builder()
            .with_root_certificates(root)
            .with_no_client_auth();
        let server_name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
        let conn = rustls::ClientConnection::new(Arc::new(client_config), server_name).unwrap();
        let mut tls = rustls::StreamOwned::new(conn, IoAdapter(plain));
        while tls.conn.is_handshaking() {
            tls.conn.complete_io(&mut tls.sock).unwrap();
        }
        let mut pkt = PacketIO::from_parts(Box::new(tls), sequence);

        let mut resp = Vec::new();
        resp.extend_from_slice(&cap.to_le_bytes());
        resp.extend_from_slice(&0x1000000u32.to_le_bytes());
        resp.push(45);
        resp.extend_from_slice(&[0u8; 23]);
        write_null_str(&mut resp, "root");
        resp.push(0);
        pkt.write_packet(&resp).unwrap();
        let ok = pkt.read_packet().unwrap();
        assert_eq!(ok[0], OK_HEADER);

        pkt.reset_sequence();
        let mut payload = vec![COM_QUERY];
        payload.extend_from_slice(b"SELECT 1");
        pkt.write_packet(&payload).unwrap();
        let first = pkt.read_packet().unwrap();
        let mut i = 0;
        let cols = read_lenenc(&first, &mut i).unwrap();
        assert_eq!(cols, 1);
    }

    #[test]
    fn test_com_stmt_prepare_execute() {
        let addr = start_server();
        let mut client = TestClient::connect(addr);
        client.handshake();
        assert!(client.query("CREATE DATABASE db1").unwrap().is_empty());
        assert!(
            client
                .query("CREATE TABLE db1.t (id INT, name VARCHAR(20))")
                .unwrap()
                .is_empty()
        );
        assert!(
            client
                .query("INSERT INTO db1.t VALUES (1, 'a'), (2, 'b')")
                .unwrap()
                .is_empty()
        );

        client.pkt.reset_sequence();
        let mut prep = vec![COM_STMT_PREPARE];
        prep.extend_from_slice(b"SELECT name FROM db1.t WHERE id = ?");
        client.pkt.write_packet(&prep).unwrap();
        let ok = client.pkt.read_packet().unwrap();
        assert_eq!(ok[0], 0x00);
        let stmt_id = u32::from_le_bytes(ok[1..5].try_into().unwrap());
        let num_params = u16::from_le_bytes(ok[7..9].try_into().unwrap());
        assert_eq!(num_params, 1);
        // CLIENT_DEPRECATE_EOF: param column def only, no EOF.
        let _param_def = client.pkt.read_packet().unwrap();

        client.pkt.reset_sequence();
        let mut exec = vec![COM_STMT_EXECUTE];
        exec.extend_from_slice(&stmt_id.to_le_bytes());
        exec.push(0); // flags
        exec.extend_from_slice(&1u32.to_le_bytes()); // iteration
        exec.push(0); // null bitmap
        exec.push(1); // new-params-bound-flag
        exec.push(TYPE_LONGLONG);
        exec.push(0); // unsigned flag
        exec.extend_from_slice(&1i64.to_le_bytes());
        client.pkt.write_packet(&exec).unwrap();
        let first = client.pkt.read_packet().unwrap();
        assert_ne!(first.first(), Some(&ERR_HEADER), "{first:?}");
        let mut i = 0;
        let cols = read_lenenc(&first, &mut i).unwrap();
        assert_eq!(cols, 1);
        let _coldef = client.pkt.read_packet().unwrap();
        // CLIENT_DEPRECATE_EOF: no EOF between defs and rows.
        let row = client.pkt.read_packet().unwrap();
        assert_eq!(row.first(), Some(&0x00), "{row:?}"); // binary row
        let ok = client.pkt.read_packet().unwrap();
        assert_eq!(ok.first(), Some(&OK_HEADER));

        client.pkt.reset_sequence();
        let mut close = vec![COM_STMT_CLOSE];
        close.extend_from_slice(&stmt_id.to_le_bytes());
        client.pkt.write_packet(&close).unwrap();
        client.quit();
    }

    #[test]
    fn test_multi_resultset() {
        let addr = start_server();
        let mut client = TestClient::connect(addr);
        let hello = client.pkt.read_packet().unwrap();
        assert_eq!(hello[0], 10);
        let mut resp = Vec::new();
        let cap = CLIENT_PROTOCOL_41
            | CLIENT_SECURE_CONNECTION
            | CLIENT_PLUGIN_AUTH
            | CLIENT_DEPRECATE_EOF
            | CLIENT_MULTI_STATEMENTS
            | CLIENT_MULTI_RESULTS;
        resp.extend_from_slice(&cap.to_le_bytes());
        resp.extend_from_slice(&0x1000000u32.to_le_bytes());
        resp.push(45);
        resp.extend_from_slice(&[0u8; 23]);
        write_null_str(&mut resp, "root");
        resp.push(0);
        client.pkt.write_packet(&resp).unwrap();
        assert_eq!(client.pkt.read_packet().unwrap()[0], OK_HEADER);

        client.pkt.reset_sequence();
        let mut payload = vec![COM_QUERY];
        payload.extend_from_slice(b"SELECT 1; SELECT 2");
        client.pkt.write_packet(&payload).unwrap();

        // First resultset
        let first = client.pkt.read_packet().unwrap();
        let mut i = 0;
        assert_eq!(read_lenenc(&first, &mut i).unwrap(), 1);
        let _ = client.pkt.read_packet().unwrap(); // coldef
        let _ = client.pkt.read_packet().unwrap(); // row
        let eof1 = client.pkt.read_packet().unwrap();
        assert_eq!(eof1.first(), Some(&OK_HEADER));
        // OK: header + affected_rows(0) + last_insert_id(0) + status
        let status1 = u16::from_le_bytes([eof1[3], eof1[4]]);
        assert_ne!(status1 & SERVER_MORE_RESULTS_EXISTS, 0, "{eof1:?}");

        // Second resultset
        let second = client.pkt.read_packet().unwrap();
        let mut i = 0;
        assert_eq!(read_lenenc(&second, &mut i).unwrap(), 1);
        let _ = client.pkt.read_packet().unwrap();
        let _ = client.pkt.read_packet().unwrap();
        let eof2 = client.pkt.read_packet().unwrap();
        assert_eq!(eof2.first(), Some(&OK_HEADER));
        let status2 = u16::from_le_bytes([eof2[3], eof2[4]]);
        assert_eq!(status2 & SERVER_MORE_RESULTS_EXISTS, 0, "{eof2:?}");
        client.quit();
    }

    #[test]
    fn test_auth_plugin_access_denied() {
        let server = Server::bind_with_grant_table("127.0.0.1:0").unwrap();
        let addr = server.local_addr().unwrap();
        thread::spawn(move || {
            let _ = server.serve();
        });
        let mut client = TestClient::connect(addr);
        let hello = client.pkt.read_packet().unwrap();
        assert_eq!(hello[0], 10);
        let mut resp = Vec::new();
        let cap = CLIENT_PROTOCOL_41
            | CLIENT_SECURE_CONNECTION
            | CLIENT_PLUGIN_AUTH
            | CLIENT_DEPRECATE_EOF;
        resp.extend_from_slice(&cap.to_le_bytes());
        resp.extend_from_slice(&0x1000000u32.to_le_bytes());
        resp.push(45);
        resp.extend_from_slice(&[0u8; 23]);
        write_null_str(&mut resp, "nobody");
        resp.push(0); // empty auth
        write_null_str(&mut resp, "mysql_native_password");
        client.pkt.write_packet(&resp).unwrap();
        let err = client.pkt.read_packet().unwrap();
        assert_eq!(err.first(), Some(&ERR_HEADER));
        assert!(String::from_utf8_lossy(&err).contains("Access denied"));
    }

    #[test]
    fn test_auth_plugin_root_ok() {
        let server = Server::bind_with_grant_table("127.0.0.1:0").unwrap();
        let addr = server.local_addr().unwrap();
        thread::spawn(move || {
            let _ = server.serve();
        });
        let mut client = TestClient::connect(addr);
        let hello = client.pkt.read_packet().unwrap();
        assert_eq!(hello[0], 10);
        let mut resp = Vec::new();
        let cap = CLIENT_PROTOCOL_41
            | CLIENT_SECURE_CONNECTION
            | CLIENT_PLUGIN_AUTH
            | CLIENT_DEPRECATE_EOF;
        resp.extend_from_slice(&cap.to_le_bytes());
        resp.extend_from_slice(&0x1000000u32.to_le_bytes());
        resp.push(45);
        resp.extend_from_slice(&[0u8; 23]);
        write_null_str(&mut resp, "root");
        resp.push(0);
        write_null_str(&mut resp, "mysql_native_password");
        client.pkt.write_packet(&resp).unwrap();
        let ok = client.pkt.read_packet().unwrap();
        assert_eq!(ok.first(), Some(&OK_HEADER));
        let rows = client.query("SELECT 1").unwrap();
        assert_eq!(rows, vec![vec!["1".to_string()]]);
        client.quit();
    }

    #[test]
    fn test_compress_capability_advertised() {
        let addr = start_server();
        let mut client = TestClient::connect(addr);
        let hello = client.pkt.read_packet().unwrap();
        assert_eq!(hello[0], 10);
        let mut i = 1;
        while i < hello.len() && hello[i] != 0 {
            i += 1;
        }
        i += 1 + 4 + 8 + 1;
        let cap_lo = u16::from_le_bytes([hello[i], hello[i + 1]]);
        i += 2 + 1 + 2;
        let cap_hi = u16::from_le_bytes([hello[i], hello[i + 1]]);
        let cap = u32::from(cap_lo) | (u32::from(cap_hi) << 16);
        assert_ne!(
            cap & sealdb_parser::mysql::CLIENT_COMPRESS,
            0,
            "server should advertise CLIENT_COMPRESS"
        );
        // Clients that omit CLIENT_COMPRESS stay on plain packets.
        client.handshake_from_hello_done();
        let rows = client.query("SELECT 1").unwrap();
        assert_eq!(rows, vec![vec!["1".to_string()]]);
        client.quit();
    }

    #[test]
    fn test_lenenc_roundtrip() {
        let mut buf = Vec::new();
        write_lenenc(&mut buf, 10);
        write_lenenc_str(&mut buf, b"hi");
        let mut i = 0;
        assert_eq!(read_lenenc(&buf, &mut i).unwrap(), 10);
        assert_eq!(read_lenenc(&buf, &mut i).unwrap(), 2);
        assert_eq!(&buf[i..], b"hi");
    }

    fn hello_scramble(hello: &[u8]) -> [u8; 20] {
        let mut i = 1;
        while i < hello.len() && hello[i] != 0 {
            i += 1;
        }
        i += 1 + 4; // version NUL + connection id
        let mut scramble = [0u8; 20];
        scramble[..8].copy_from_slice(&hello[i..i + 8]);
        i += 8 + 1 + 2 + 1 + 2 + 2 + 1 + 10;
        scramble[8..].copy_from_slice(&hello[i..i + 12]);
        scramble
    }

    fn start_password_server() -> std::net::SocketAddr {
        let server = Server::bind_with_grant_table("127.0.0.1:0").unwrap();
        let addr = server.local_addr().unwrap();
        thread::spawn(move || {
            let _ = server.serve();
        });
        addr
    }

    fn try_login(
        addr: std::net::SocketAddr,
        user: &str,
        password: &str,
    ) -> Result<PacketIO, String> {
        let mut client = TestClient::connect(addr);
        let hello = client.pkt.read_packet().unwrap();
        let scramble = hello_scramble(&hello);
        let auth = sealdb_privilege::native_password_auth_response(password, &scramble);
        let mut resp = Vec::new();
        let cap = CLIENT_PROTOCOL_41
            | CLIENT_SECURE_CONNECTION
            | CLIENT_PLUGIN_AUTH
            | CLIENT_DEPRECATE_EOF;
        resp.extend_from_slice(&cap.to_le_bytes());
        resp.extend_from_slice(&0x1000000u32.to_le_bytes());
        resp.push(45);
        resp.extend_from_slice(&[0u8; 23]);
        write_null_str(&mut resp, user);
        resp.push(auth.len() as u8);
        resp.extend_from_slice(&auth);
        write_null_str(&mut resp, "mysql_native_password");
        client.pkt.write_packet(&resp).unwrap();
        let reply = client.pkt.read_packet().unwrap();
        if reply.first() == Some(&ERR_HEADER) {
            return Err(String::from_utf8_lossy(&reply[9..]).into_owned());
        }
        assert_eq!(reply.first(), Some(&OK_HEADER), "{reply:?}");
        Ok(client.pkt)
    }

    #[test]
    fn test_password_auth_verification() {
        let addr = start_password_server();
        let mut admin = TestClient::connect(addr);
        admin.handshake();
        admin
            .query("CREATE USER 'alice'@'%' IDENTIFIED BY 's3cret'")
            .unwrap();

        // Correct password authenticates and keeps the session usable.
        let mut ok_pkt = try_login(addr, "alice", "s3cret").unwrap();
        ok_pkt.reset_sequence();
        let mut payload = vec![COM_QUERY];
        payload.extend_from_slice(b"SELECT 1");
        ok_pkt.write_packet(&payload).unwrap();
        let first = ok_pkt.read_packet().unwrap();
        assert_ne!(first.first(), Some(&ERR_HEADER), "{first:?}");

        // Wrong password reports `using password: YES`.
        let err = try_login(addr, "alice", "wrong").err().unwrap();
        assert!(err.contains("using password: YES"), "{err}");
        // Empty password reports `using password: NO`.
        let err = try_login(addr, "alice", "").err().unwrap();
        assert!(err.contains("using password: NO"), "{err}");
        // Unknown account is denied.
        let err = try_login(addr, "nobody", "s3cret").err().unwrap();
        assert!(err.contains("Access denied"), "{err}");
        admin.quit();
    }

    #[test]
    fn test_semicolon_in_string_without_multi_statements() {
        let addr = start_server();
        let mut client = TestClient::connect(addr);
        client.handshake();
        let rows = client.query("SELECT 'a;b' AS s").unwrap();
        assert_eq!(rows, vec![vec!["a;b".to_string()]]);
        // Without CLIENT_MULTI_STATEMENTS the first top-level statement runs.
        let rows = client.query("SELECT 1; SELECT 2").unwrap();
        assert_eq!(rows, vec![vec!["1".to_string()]]);
        client.quit();
    }

    #[test]
    fn test_binary_params_typed_and_cached() {
        let addr = start_server();
        let mut client = TestClient::connect(addr);
        client.handshake();

        assert!(client.query("CREATE DATABASE bdb").unwrap().is_empty());
        assert!(
            client
                .query("CREATE TABLE bdb.t (d DOUBLE)")
                .unwrap()
                .is_empty()
        );
        assert!(
            client
                .query("INSERT INTO bdb.t VALUES (2.5), (-7.25)")
                .unwrap()
                .is_empty()
        );
        client.pkt.reset_sequence();
        let mut prep = vec![COM_STMT_PREPARE];
        prep.extend_from_slice(b"SELECT d FROM bdb.t WHERE d = ?");
        client.pkt.write_packet(&prep).unwrap();
        let ok = client.pkt.read_packet().unwrap();
        assert_eq!(ok[0], 0x00);
        let stmt_id = u32::from_le_bytes(ok[1..5].try_into().unwrap());
        assert_eq!(u16::from_le_bytes(ok[7..9].try_into().unwrap()), 1);
        let _param_def = client.pkt.read_packet().unwrap();

        let execute = |client: &mut TestClient, new_params: bool, value: f64| {
            client.pkt.reset_sequence();
            let mut exec = vec![COM_STMT_EXECUTE];
            exec.extend_from_slice(&stmt_id.to_le_bytes());
            exec.push(0); // flags
            exec.extend_from_slice(&1u32.to_le_bytes()); // iteration
            exec.push(0); // null bitmap
            exec.push(u8::from(new_params));
            if new_params {
                exec.push(sealdb_parser::mysql::TYPE_DOUBLE);
                exec.push(0); // unsigned flag
            }
            exec.extend_from_slice(&value.to_le_bytes());
            client.pkt.write_packet(&exec).unwrap();
            let first = client.pkt.read_packet().unwrap();
            assert_ne!(first.first(), Some(&ERR_HEADER), "{first:?}");
            let mut i = 0;
            assert_eq!(read_lenenc(&first, &mut i).unwrap(), 1);
            let coldef = client.pkt.read_packet().unwrap();
            // Column metadata carries DOUBLE (byte at offset after names) and
            // the row encodes the value as 8 little-endian IEEE bytes.
            let row = client.pkt.read_packet().unwrap();
            assert_eq!(row.first(), Some(&0x00), "{row:?}");
            assert_eq!(row.len(), 2 + 8);
            let decoded = f64::from_le_bytes(row[2..10].try_into().unwrap());
            let eof = client.pkt.read_packet().unwrap();
            assert_eq!(eof.first(), Some(&OK_HEADER));
            (coldef, decoded)
        };

        let (coldef, decoded) = execute(&mut client, true, 2.5);
        assert!(decoded == 2.5, "{decoded}");
        assert!(
            coldef
                .windows(1)
                .any(|w| w[0] == sealdb_parser::mysql::TYPE_DOUBLE),
            "binary column metadata should use TYPE_DOUBLE"
        );
        // new-params-bound-flag = 0 reuses the cached parameter type.
        let (_, decoded) = execute(&mut client, false, -7.25);
        assert!(decoded == -7.25, "{decoded}");
        client.quit();
    }

    #[test]
    fn test_max_connections_limit() {
        let server = Server::bind("127.0.0.1:0").unwrap().with_max_connections(1);
        let addr = server.local_addr().unwrap();
        thread::spawn(move || {
            let _ = server.serve();
        });
        let mut first = TestClient::connect(addr);
        first.handshake();
        thread::sleep(Duration::from_millis(50));
        let mut second = TestClient::connect(addr);
        let pkt = second.pkt.read_packet().unwrap();
        assert_eq!(pkt.first(), Some(&ERR_HEADER), "{pkt:?}");
        let message = String::from_utf8_lossy(&pkt[9..]).into_owned();
        assert!(message.contains("Too many connections"), "{message}");
        first.quit();
    }

    #[test]
    fn test_status_http_endpoint() {
        let server = Server::bind("127.0.0.1:0")
            .unwrap()
            .with_status_addr("127.0.0.1:0")
            .unwrap();
        let status_addr = server.status_addr().unwrap();
        thread::spawn(move || {
            let _ = server.serve();
        });
        let mut stream = TcpStream::connect_timeout(&status_addr, Duration::from_secs(2)).unwrap();
        stream
            .write_all(b"GET /status HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        assert!(response.contains("200 OK"), "{response}");
        assert!(response.contains("\"connections\""), "{response}");
        assert!(
            response.contains("\"shutdown_requested\":false"),
            "{response}"
        );
    }

    #[test]
    fn test_shutdown_drains_and_stops_server() {
        let server = Server::bind("127.0.0.1:0")
            .unwrap()
            .with_drain_timeout(Duration::from_millis(500));
        let addr = server.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let _ = server.serve();
            let _ = tx.send(());
        });
        let mut client = TestClient::connect(addr);
        client.handshake();
        assert!(client.query("SHUTDOWN").unwrap().is_empty());
        client.quit();
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
    }
}
