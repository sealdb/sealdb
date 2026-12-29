/// clientConn handshake + COM_QUERY (TiDB `pkg/server/conn.go`).
/// Completeness wave: compression, COM_STMT_*, COM_FIELD_LIST,
/// auth plugins, binary protocol, multi-result-set.
use crate::internal::packetio::{
    ConnIo, PacketIO, read_lenenc, read_null_str, write_lenenc, write_lenenc_str, write_null_str,
};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use sealdb_errno::{ERR_ACCESS_DENIED_ERROR, ERR_UNKNOWN_ERROR, Error, Result};
use sealdb_executor::QueryResult;
use sealdb_parser::ast::UserIdentity;
use sealdb_parser::mysql::{
    CLIENT_COMPRESS, CLIENT_CONNECT_WITH_DB, CLIENT_DEPRECATE_EOF, CLIENT_MULTI_RESULTS,
    CLIENT_MULTI_STATEMENTS, CLIENT_PLUGIN_AUTH, CLIENT_PLUGIN_AUTH_LENENC_CLIENT_DATA,
    CLIENT_SECURE_CONNECTION, CLIENT_SSL, COM_INIT_DB, COM_PING, COM_QUERY, COM_QUIT,
    COM_STMT_CLOSE, COM_STMT_EXECUTE, COM_STMT_PREPARE, DEFAULT_CAPABILITY, DEFAULT_CHARSET_ID,
    EOF_HEADER, ERR_HEADER, NULL_LENENC, OK_HEADER, SERVER_MORE_RESULTS_EXISTS,
    SERVER_STATUS_AUTOCOMMIT, SERVER_VERSION, TYPE_DOUBLE, TYPE_LONGLONG, TYPE_NULL,
    TYPE_VAR_STRING,
};
use sealdb_session::Session;
use sealdb_types::{Datum, MyDecimal, Time, TimeType};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const TYPE_DECIMAL: u8 = 0x00;
const TYPE_TINY: u8 = 0x01;
const TYPE_SHORT: u8 = 0x02;
const TYPE_LONG: u8 = 0x03;
const TYPE_FLOAT: u8 = 0x04;
const TYPE_TIMESTAMP: u8 = 0x07;
const TYPE_INT24: u8 = 0x09;
const TYPE_DATE: u8 = 0x0a;
const TYPE_TIME: u8 = 0x0b;
const TYPE_DATETIME: u8 = 0x0c;
const TYPE_YEAR: u8 = 0x0d;
const TYPE_NEWDATE: u8 = 0x0e;
const TYPE_VARCHAR: u8 = 0x0f;
const TYPE_BIT: u8 = 0x10;
const TYPE_TIMESTAMP2: u8 = 0x11;
const TYPE_DATETIME2: u8 = 0x12;
const TYPE_TIME2: u8 = 0x13;
const TYPE_JSON: u8 = 0xf5;
const TYPE_ENUM: u8 = 0xf7;
const TYPE_SET: u8 = 0xf8;
const TYPE_STRING: u8 = 0xfe;
const TYPE_GEOMETRY: u8 = 0xff;

#[derive(Clone)]
struct PreparedStmt {
    sql: String,
    num_params: u16,
    /// Last parameter `(type, unsigned)` metadata from COM_STMT_EXECUTE when
    /// the client does not resend it (`new-params-bound-flag = 0`).
    param_types: Vec<(u8, bool)>,
}

enum Dispatch {
    Continue,
    Quit,
}

pub struct ClientConn {
    pkt: PacketIO,
    session: Session,
    capability: u32,
    connection_id: u32,
    tls: Option<Arc<ServerConfig>>,
    ssl_active: bool,
    prepared: HashMap<u32, PreparedStmt>,
    next_stmt_id: u32,
    /// Random 20-byte `mysql_native_password` scramble sent in the handshake.
    scramble: [u8; 20],
    /// Client host used to match `mysql.user` host patterns during login.
    client_host: String,
}

impl ClientConn {
    pub fn from_tcp(stream: impl ConnIo + 'static, connection_id: u32) -> Self {
        Self::with_session(stream, connection_id, Session::new(), None)
    }

    pub fn from_tcp_session(
        stream: impl ConnIo + 'static,
        connection_id: u32,
        session: Session,
    ) -> Self {
        Self::with_session(stream, connection_id, session, None)
    }

    pub fn with_tls(
        stream: impl ConnIo + 'static,
        connection_id: u32,
        session: Session,
        tls: Arc<ServerConfig>,
    ) -> Self {
        Self::with_session(stream, connection_id, session, Some(tls))
    }

    pub fn with_session(
        stream: impl ConnIo + 'static,
        connection_id: u32,
        session: Session,
        tls: Option<Arc<ServerConfig>>,
    ) -> Self {
        Self {
            pkt: PacketIO::new(stream),
            session,
            capability: DEFAULT_CAPABILITY,
            connection_id,
            tls,
            ssl_active: false,
            prepared: HashMap::new(),
            next_stmt_id: 1,
            scramble: generate_scramble(connection_id),
            client_host: "localhost".to_string(),
        }
    }

    /// Set the peer host used for `mysql.user` host-pattern matching.
    pub fn with_client_host(mut self, host: impl Into<String>) -> Self {
        self.client_host = host.into();
        self
    }

    pub fn run(&mut self) -> Result<()> {
        self.handshake()?;
        loop {
            self.pkt.reset_sequence();
            let data = match self.pkt.read_packet() {
                Ok(data) => data,
                Err(_) => break,
            };
            if data.is_empty() {
                continue;
            }
            match self.dispatch(&data) {
                Ok(Dispatch::Quit) => break,
                Ok(Dispatch::Continue) => {}
                Err(err) => self.write_error(&err)?,
            }
        }
        Ok(())
    }

    fn server_capability(&self) -> u32 {
        let mut cap = DEFAULT_CAPABILITY;
        if self.tls.is_some() {
            cap |= CLIENT_SSL;
        }
        cap
    }

    fn handshake(&mut self) -> Result<()> {
        self.write_handshake()?;
        let resp = self.pkt.read_packet()?;
        if is_ssl_request(&resp) {
            self.upgrade_tls()?;
            let resp = self.pkt.read_packet()?;
            return self.finish_handshake(&resp);
        }
        self.finish_handshake(&resp)
    }

    fn finish_handshake(&mut self, resp: &[u8]) -> Result<()> {
        let parsed = parse_handshake_response(resp)?;
        self.capability = parsed.capability;
        let mut auth_response = parsed.auth_response;
        // Auth plugin: stay on mysql_native_password; switch clients that ask otherwise.
        if !parsed.auth_plugin.is_empty()
            && parsed.auth_plugin != "mysql_native_password"
            && self.capability & CLIENT_PLUGIN_AUTH != 0
        {
            self.write_auth_switch("mysql_native_password")?;
            auth_response = self.pkt.read_packet()?;
        }
        let user = if parsed.user.is_empty() {
            "root".to_string()
        } else {
            parsed.user
        };
        let identity = {
            let privs = self.session.privilege_manager();
            if privs.skip_grant_table() {
                UserIdentity::new(user, "%")
            } else {
                privs.resolve_login(&user, &self.client_host)
            }
        };
        if let Err(err) = self.authenticate(&identity, &auth_response) {
            self.write_error(&err)?;
            return Err(err);
        }
        self.session.set_current_user(identity);
        if let Some(db) = parsed.db.filter(|s| !s.is_empty())
            && let Err(err) = self.session.execute_stmt(&format!("USE `{db}`"))
        {
            self.write_error(&err)?;
            return Err(err);
        }
        // OK packet is still uncompressed; enable zlib afterwards.
        self.write_ok()?;
        if parsed.capability & CLIENT_COMPRESS != 0
            && self.server_capability() & CLIENT_COMPRESS != 0
        {
            self.pkt.set_compressed(true);
        }
        Ok(())
    }

    fn authenticate(&self, user: &UserIdentity, auth_response: &[u8]) -> Result<()> {
        let privs = self.session.privilege_manager();
        // Mirror TiDB's `skip-grant-table` mode: authentication and privilege
        // checks are bypassed when grant tables are disabled.
        if privs.skip_grant_table() {
            return Ok(());
        }
        if privs.verify_password(user, &self.scramble, auth_response) {
            return Ok(());
        }
        let using_password = if auth_response.is_empty() {
            "NO"
        } else {
            "YES"
        };
        Err(Error::new(
            ERR_ACCESS_DENIED_ERROR,
            format!(
                "Access denied for user '{}'@'{}' (using password: {})",
                user.username, user.hostname, using_password
            ),
        ))
    }

    fn write_auth_switch(&mut self, plugin: &str) -> Result<()> {
        let mut payload = vec![0xfe];
        write_null_str(&mut payload, plugin);
        payload.extend_from_slice(&self.scramble);
        payload.push(0);
        self.pkt.write_packet(&payload)
    }

    fn upgrade_tls(&mut self) -> Result<()> {
        let Some(config) = self.tls.clone() else {
            return Err(Error::new(
                ERR_UNKNOWN_ERROR,
                "SSL connection requested but server has no certificate",
            ));
        };
        let plain = self.pkt.take_stream();
        let conn = ServerConnection::new(config)
            .map_err(|e| Error::new(ERR_UNKNOWN_ERROR, format!("tls: {e}")))?;
        let tls_stream = StreamOwned::new(conn, IoAdapter(plain));
        self.pkt.set_stream(Box::new(tls_stream));
        self.ssl_active = true;
        Ok(())
    }

    fn write_handshake(&mut self) -> Result<()> {
        let mut payload = Vec::new();
        payload.push(10);
        write_null_str(&mut payload, SERVER_VERSION);
        payload.extend_from_slice(&self.connection_id.to_le_bytes());
        let (part1, part2) = self.scramble.split_at(8);
        payload.extend_from_slice(part1); // auth-plugin-data-part-1
        payload.push(0);
        let cap = self.server_capability();
        payload.extend_from_slice(&(cap as u16).to_le_bytes());
        payload.push(DEFAULT_CHARSET_ID);
        payload.extend_from_slice(&SERVER_STATUS_AUTOCOMMIT.to_le_bytes());
        payload.extend_from_slice(&((cap >> 16) as u16).to_le_bytes());
        payload.push(21);
        payload.extend_from_slice(&[0u8; 10]);
        payload.extend_from_slice(part2); // auth-plugin-data-part-2
        payload.push(0);
        write_null_str(&mut payload, "mysql_native_password");
        self.pkt.write_packet(&payload)
    }

    fn dispatch(&mut self, data: &[u8]) -> Result<Dispatch> {
        // TiDB tags statement errors with the client connection id
        // (`… [conn=17]`, e.g. error 8175 memory quota).
        sealdb_expression::set_connection_id(u64::from(self.connection_id));
        let cmd = data[0];
        let payload = &data[1..];
        match cmd {
            COM_QUIT => Ok(Dispatch::Quit),
            COM_PING => {
                self.write_ok()?;
                Ok(Dispatch::Continue)
            }
            COM_INIT_DB => {
                let db = String::from_utf8_lossy(payload)
                    .trim_end_matches('\0')
                    .to_string();
                self.session.execute_stmt(&format!("USE `{db}`"))?;
                self.write_ok()?;
                Ok(Dispatch::Continue)
            }
            COM_QUERY => {
                let mut sql = String::from_utf8_lossy(payload).into_owned();
                if sql.ends_with('\0') {
                    sql.pop();
                }
                self.handle_query(&sql)?;
                Ok(Dispatch::Continue)
            }
            COM_STMT_PREPARE => {
                self.handle_stmt_prepare(payload)?;
                Ok(Dispatch::Continue)
            }
            COM_STMT_EXECUTE => {
                self.handle_stmt_execute(payload)?;
                Ok(Dispatch::Continue)
            }
            COM_STMT_CLOSE => {
                if payload.len() >= 4 {
                    let id = u32::from_le_bytes(payload[0..4].try_into().unwrap());
                    self.prepared.remove(&id);
                }
                Ok(Dispatch::Continue)
            }
            other => Err(Error::unsupported(format!("command {other}"))),
        }
    }

    fn handle_stmt_prepare(&mut self, payload: &[u8]) -> Result<()> {
        let sql = String::from_utf8_lossy(payload)
            .trim_end_matches('\0')
            .to_string();
        let num_params = sealdb_parser::prepare::count_placeholders(&sql) as u16;
        let id = self.next_stmt_id;
        self.next_stmt_id = self.next_stmt_id.wrapping_add(1);
        self.prepared.insert(
            id,
            PreparedStmt {
                sql: sql.clone(),
                num_params,
                param_types: Vec::new(),
            },
        );
        // COM_STMT_PREPARE OK
        let mut pkt = vec![0x00];
        pkt.extend_from_slice(&id.to_le_bytes());
        pkt.extend_from_slice(&0u16.to_le_bytes()); // num_columns (unknown until execute)
        pkt.extend_from_slice(&num_params.to_le_bytes());
        pkt.push(0); // filler
        pkt.extend_from_slice(&0u16.to_le_bytes()); // warnings
        self.pkt.write_packet(&pkt)?;
        if num_params > 0 {
            for _ in 0..num_params {
                self.pkt.write_packet(&column_def("?"))?;
            }
            if self.capability & CLIENT_DEPRECATE_EOF == 0 {
                self.write_eof()?;
            }
        }
        Ok(())
    }

    fn handle_stmt_execute(&mut self, payload: &[u8]) -> Result<()> {
        if payload.len() < 9 {
            return Err(Error::new(ERR_UNKNOWN_ERROR, "truncated COM_STMT_EXECUTE"));
        }
        let id = u32::from_le_bytes(payload[0..4].try_into().unwrap());
        let stmt = self
            .prepared
            .get(&id)
            .ok_or_else(|| {
                Error::new(
                    ERR_UNKNOWN_ERROR,
                    format!("Unknown prepared statement id {id}"),
                )
            })?
            .clone();
        let (params, new_types) = parse_binary_params(payload, stmt.num_params, &stmt.param_types)?;
        if let Some(types) = new_types
            && let Some(entry) = self.prepared.get_mut(&id)
        {
            entry.param_types = types;
        }
        let sql = sealdb_parser::prepare::bind_placeholders(&stmt.sql, &params)?;
        // Domain plan cache keyed by unbound prepared SQL (with `?`).
        match self
            .session
            .execute_cached_stmt_with_key(&sql, Some(stmt.sql.as_str()))
        {
            Ok(result) => {
                if result.columns.is_empty() {
                    self.write_ok()
                } else {
                    self.write_binary_resultset(&result)
                }
            }
            Err(err) => self.write_error(&err),
        }
    }

    fn write_binary_resultset(&mut self, result: &QueryResult) -> Result<()> {
        let kinds = binary_column_kinds(result);
        let mut count = Vec::new();
        write_lenenc(&mut count, result.columns.len() as u64);
        self.pkt.write_packet(&count)?;
        for (name, kind) in result.columns.iter().zip(kinds.iter()) {
            self.pkt.write_packet(&column_def_typed(name, *kind))?;
        }
        let deprecate_eof = self.capability & CLIENT_DEPRECATE_EOF != 0;
        if !deprecate_eof {
            self.write_eof_status(false)?;
        }
        for row in &result.rows {
            self.pkt.write_packet(&binary_row_packet(row, &kinds))?;
        }
        if deprecate_eof {
            self.write_ok_status(false)
        } else {
            self.write_eof_status(false)
        }
    }

    fn handle_query(&mut self, sql: &str) -> Result<()> {
        if sql.trim().is_empty() {
            return self.write_ok_status(false);
        }
        // Multi-statements require CLIENT_MULTI_STATEMENTS; otherwise execute
        // the first statement, split with MySQL lexical rules so semicolons
        // inside literals/comments are preserved.
        let first;
        let sql = if self.capability & CLIENT_MULTI_STATEMENTS == 0 {
            first = sealdb_parser::prepare::first_statement(sql);
            first.as_str()
        } else {
            sql
        };
        if sql.trim().is_empty() {
            return self.write_ok_status(false);
        }
        match self.session.execute_all(sql) {
            Ok(results) => {
                let multi = self.capability & CLIENT_MULTI_RESULTS != 0 && results.len() > 1;
                for (i, result) in results.iter().enumerate() {
                    let more = multi && i + 1 < results.len();
                    if result.columns.is_empty() {
                        self.write_ok_status(more)?;
                    } else {
                        self.write_resultset_status(result, more)?;
                    }
                }
                Ok(())
            }
            Err(err) => self.write_error(&err),
        }
    }

    fn write_resultset_status(&mut self, result: &QueryResult, more: bool) -> Result<()> {
        let mut count = Vec::new();
        write_lenenc(&mut count, result.columns.len() as u64);
        self.pkt.write_packet(&count)?;
        for name in &result.columns {
            self.pkt.write_packet(&column_def(name))?;
        }
        let deprecate_eof = self.capability & CLIENT_DEPRECATE_EOF != 0;
        if !deprecate_eof {
            self.write_eof_status(more)?;
        }
        for row in &result.rows {
            self.pkt.write_packet(&row_packet(row))?;
        }
        if deprecate_eof {
            self.write_ok_status(more)
        } else {
            self.write_eof_status(more)
        }
    }

    fn write_ok(&mut self) -> Result<()> {
        self.write_ok_status(false)
    }

    fn write_ok_status(&mut self, more: bool) -> Result<()> {
        let mut status = SERVER_STATUS_AUTOCOMMIT;
        if more {
            status |= SERVER_MORE_RESULTS_EXISTS;
        }
        let mut payload = vec![OK_HEADER];
        write_lenenc(&mut payload, 0);
        write_lenenc(&mut payload, 0);
        payload.extend_from_slice(&status.to_le_bytes());
        payload.extend_from_slice(&0u16.to_le_bytes());
        self.pkt.write_packet(&payload)
    }

    fn write_eof(&mut self) -> Result<()> {
        self.write_eof_status(false)
    }

    fn write_eof_status(&mut self, more: bool) -> Result<()> {
        let mut status = SERVER_STATUS_AUTOCOMMIT;
        if more {
            status |= SERVER_MORE_RESULTS_EXISTS;
        }
        let mut payload = vec![EOF_HEADER];
        payload.extend_from_slice(&0u16.to_le_bytes());
        payload.extend_from_slice(&status.to_le_bytes());
        self.pkt.write_packet(&payload)
    }

    fn write_error(&mut self, err: &Error) -> Result<()> {
        let mut payload = vec![ERR_HEADER];
        payload.extend_from_slice(&(err.code as u16).to_le_bytes());
        payload.push(b'#');
        let state = if err.sqlstate.len() == 5 {
            err.sqlstate.as_bytes()
        } else {
            b"HY000"
        };
        payload.extend_from_slice(state);
        payload.extend_from_slice(err.message.as_bytes());
        self.pkt.write_packet(&payload)
    }

    pub fn ssl_active(&self) -> bool {
        self.ssl_active
    }
}

/// Adapter so `Box<dyn ConnIo>` implements Read+Write for rustls StreamOwned.
pub struct IoAdapter(pub Box<dyn ConnIo>);

impl Read for IoAdapter {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(buf)
    }
}

impl Write for IoAdapter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

/// MySQL protocol 4.1 SSLRequest is a 32-byte truncated HandshakeResponse
/// with `CLIENT_SSL` set.
pub fn is_ssl_request(data: &[u8]) -> bool {
    if data.len() != 32 {
        return false;
    }
    let capability = u32::from_le_bytes(data[0..4].try_into().unwrap());
    capability & CLIENT_SSL != 0
}

struct HandshakeResponse {
    capability: u32,
    user: String,
    auth_response: Vec<u8>,
    db: Option<String>,
    auth_plugin: String,
}

fn parse_handshake_response(data: &[u8]) -> Result<HandshakeResponse> {
    if data.len() < 32 {
        return Ok(HandshakeResponse {
            capability: DEFAULT_CAPABILITY,
            user: String::new(),
            auth_response: Vec::new(),
            db: None,
            auth_plugin: String::new(),
        });
    }
    let capability = u32::from_le_bytes(data[0..4].try_into().unwrap());
    let mut i = 32;
    let user = read_null_str(data, &mut i);
    let auth_response = if capability & CLIENT_PLUGIN_AUTH_LENENC_CLIENT_DATA != 0 {
        let n = read_lenenc(data, &mut i)? as usize;
        let end = (i + n).min(data.len());
        let value = data[i..end].to_vec();
        i = end;
        value
    } else if capability & CLIENT_SECURE_CONNECTION != 0 {
        if i < data.len() {
            let n = data[i] as usize;
            i += 1;
            let end = (i + n).min(data.len());
            let value = data[i..end].to_vec();
            i = end;
            value
        } else {
            Vec::new()
        }
    } else {
        // Pre-4.1 clients send a NUL-terminated auth response.
        let start = i;
        while i < data.len() && data[i] != 0 {
            i += 1;
        }
        let value = data[start..i].to_vec();
        if i < data.len() {
            i += 1;
        }
        value
    };
    let db = if capability & CLIENT_CONNECT_WITH_DB != 0 {
        Some(read_null_str(data, &mut i))
    } else {
        None
    };
    let auth_plugin = if capability & CLIENT_PLUGIN_AUTH != 0 && i < data.len() {
        read_null_str(data, &mut i)
    } else {
        String::new()
    };
    Ok(HandshakeResponse {
        capability,
        user,
        auth_response,
        db,
        auth_plugin,
    })
}

fn column_def(name: &str) -> Vec<u8> {
    column_def_typed(name, BinaryColumnKind::VarString)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BinaryColumnKind {
    LongSigned,
    LongUnsigned,
    Double,
    VarString,
}

impl BinaryColumnKind {
    fn metadata(self) -> (u8, u16, u16, u32) {
        // (type, flags, charset, column_length)
        match self {
            Self::LongSigned => (TYPE_LONGLONG, 0, 63, 20),
            Self::LongUnsigned => (TYPE_LONGLONG, 0x20, 63, 21),
            Self::Double => (TYPE_DOUBLE, 0, 63, 22),
            Self::VarString => (TYPE_VAR_STRING, 0, 33, 1024),
        }
    }
}

fn binary_column_kinds(result: &QueryResult) -> Vec<BinaryColumnKind> {
    (0..result.columns.len())
        .map(|idx| {
            let mut kind: Option<BinaryColumnKind> = None;
            for row in &result.rows {
                let Some(value) = row.get(idx) else { continue };
                if value.is_null() {
                    continue;
                }
                let cell = match value {
                    Datum::I64(_) | Datum::Year(_) | Datum::Bool(_) => BinaryColumnKind::LongSigned,
                    Datum::U64(_) => BinaryColumnKind::LongUnsigned,
                    Datum::F64(_) => BinaryColumnKind::Double,
                    _ => BinaryColumnKind::VarString,
                };
                match kind {
                    None => kind = Some(cell),
                    Some(prev) if prev != cell => return BinaryColumnKind::VarString,
                    _ => {}
                }
            }
            kind.unwrap_or(BinaryColumnKind::VarString)
        })
        .collect()
}

fn column_def_typed(name: &str, kind: BinaryColumnKind) -> Vec<u8> {
    let (type_code, flags, charset, column_len) = kind.metadata();
    let mut buf = Vec::new();
    write_lenenc_str(&mut buf, b"def");
    write_lenenc_str(&mut buf, b"");
    write_lenenc_str(&mut buf, b"");
    write_lenenc_str(&mut buf, b"");
    write_lenenc_str(&mut buf, name.as_bytes());
    write_lenenc_str(&mut buf, name.as_bytes());
    buf.push(0x0c);
    buf.extend_from_slice(&charset.to_le_bytes());
    buf.extend_from_slice(&column_len.to_le_bytes());
    buf.push(type_code);
    buf.extend_from_slice(&flags.to_le_bytes());
    buf.push(0);
    buf.extend_from_slice(&[0, 0]);
    buf
}

fn row_packet(row: &[Datum]) -> Vec<u8> {
    let mut buf = Vec::new();
    for value in row {
        if value.is_null() {
            buf.push(NULL_LENENC);
        } else {
            write_lenenc_str(&mut buf, &value.as_bytes());
        }
    }
    buf
}

type BinaryParamTypes = Vec<(u8, bool)>;
type BinaryParamValues = (Vec<Datum>, Option<BinaryParamTypes>);

/// Parse COM_STMT_EXECUTE binary parameters (null-bitmap + types + values).
/// Returns the values and, when the client sent a new type block, that block
/// so the connection can reuse it for following executions.
fn parse_binary_params(
    payload: &[u8],
    num_params: u16,
    cached_types: &[(u8, bool)],
) -> Result<BinaryParamValues> {
    if num_params == 0 {
        return Ok((Vec::new(), None));
    }
    // stmt_id(4) + flags(1) + iteration_count(4) = 9
    let mut i = 9;
    let null_len = (num_params as usize).div_ceil(8);
    if payload.len() < i + null_len + 1 {
        return Err(Error::new(ERR_UNKNOWN_ERROR, "truncated execute params"));
    }
    let null_bitmap = &payload[i..i + null_len];
    i += null_len;
    let new_params = payload[i];
    i += 1;
    let mut new_types = None;
    let types: Vec<(u8, bool)> = if new_params == 1 {
        let mut types = Vec::with_capacity(num_params as usize);
        for _ in 0..num_params {
            if i + 2 > payload.len() {
                return Err(Error::new(ERR_UNKNOWN_ERROR, "truncated param types"));
            }
            types.push((payload[i], payload[i + 1] & 0x80 != 0));
            i += 2; // type + unsigned flag
        }
        new_types = Some(types.clone());
        types
    } else if cached_types.len() == num_params as usize {
        cached_types.to_vec()
    } else {
        // No type block was bound yet; the protocol requires one on the first
        // execute, so fall back to string decoding rather than misreading.
        vec![(TYPE_VAR_STRING, false); num_params as usize]
    };
    let mut out = Vec::with_capacity(num_params as usize);
    for (idx, (ty, unsigned)) in types.into_iter().enumerate() {
        if null_bitmap[idx / 8] & (1 << (idx % 8)) != 0 {
            out.push(Datum::Null);
            continue;
        }
        out.push(read_binary_value(payload, &mut i, ty, unsigned)?);
    }
    Ok((out, new_types))
}

fn read_binary_slice<'a>(data: &'a [u8], i: &mut usize, width: usize) -> Result<&'a [u8]> {
    if *i + width > data.len() {
        return Err(Error::new(ERR_UNKNOWN_ERROR, "truncated binary param"));
    }
    let slice = &data[*i..*i + width];
    *i += width;
    Ok(slice)
}

fn read_lenenc_bytes<'a>(data: &'a [u8], i: &mut usize) -> Result<&'a [u8]> {
    let n = read_lenenc(data, i)? as usize;
    read_binary_slice(data, i, n)
}

fn read_binary_value(data: &[u8], i: &mut usize, ty: u8, unsigned: bool) -> Result<Datum> {
    match ty {
        TYPE_NULL => Ok(Datum::Null),
        TYPE_TINY => {
            let b = read_binary_slice(data, i, 1)?;
            Ok(Datum::I64(if unsigned {
                i64::from(b[0])
            } else {
                i64::from(b[0] as i8)
            }))
        }
        TYPE_SHORT | TYPE_YEAR => {
            let b = read_binary_slice(data, i, 2)?;
            let v = u16::from_le_bytes([b[0], b[1]]);
            if ty == TYPE_YEAR {
                Ok(Datum::Year(i64::from(v)))
            } else if unsigned {
                Ok(Datum::I64(i64::from(v)))
            } else {
                Ok(Datum::I64(i64::from(v as i16)))
            }
        }
        TYPE_LONG => {
            let b = read_binary_slice(data, i, 4)?;
            let v = u32::from_le_bytes(b.try_into().unwrap());
            if unsigned {
                Ok(Datum::U64(u64::from(v)))
            } else {
                Ok(Datum::I64(i64::from(v as i32)))
            }
        }
        TYPE_INT24 => {
            // Protocol encodes INT24 as a 4-byte little-endian integer.
            let b = read_binary_slice(data, i, 4)?;
            let v = u32::from_le_bytes(b.try_into().unwrap());
            if unsigned {
                Ok(Datum::U64(u64::from(v)))
            } else {
                Ok(Datum::I64(i64::from(v as i32)))
            }
        }
        TYPE_LONGLONG => {
            let b = read_binary_slice(data, i, 8)?;
            let v = u64::from_le_bytes(b.try_into().unwrap());
            if unsigned {
                Ok(Datum::U64(v))
            } else {
                Ok(Datum::I64(v as i64))
            }
        }
        TYPE_FLOAT => {
            let b = read_binary_slice(data, i, 4)?;
            let v = f32::from_le_bytes(b.try_into().unwrap());
            Ok(Datum::F64(f64::from(v)))
        }
        TYPE_DOUBLE => {
            let b = read_binary_slice(data, i, 8)?;
            let v = f64::from_le_bytes(b.try_into().unwrap());
            Ok(Datum::F64(v))
        }
        TYPE_DECIMAL | 0xf6 => {
            let bytes = read_lenenc_bytes(data, i)?;
            let text = std::str::from_utf8(bytes)
                .map_err(|_| Error::new(ERR_UNKNOWN_ERROR, "invalid decimal param"))?;
            Ok(Datum::Decimal(MyDecimal::parse(text)?))
        }
        TYPE_DATE | TYPE_NEWDATE => {
            let time = read_binary_datetime(data, i, TimeType::Date)?;
            Ok(Datum::Time(time))
        }
        TYPE_DATETIME | TYPE_DATETIME2 => {
            let time = read_binary_datetime(data, i, TimeType::Datetime)?;
            Ok(Datum::Time(time))
        }
        TYPE_TIMESTAMP | TYPE_TIMESTAMP2 => {
            let time = read_binary_datetime(data, i, TimeType::Timestamp)?;
            Ok(Datum::Time(time))
        }
        TYPE_TIME | TYPE_TIME2 => {
            let time = read_binary_duration(data, i)?;
            Ok(Datum::Time(time))
        }
        TYPE_BIT => {
            let bytes = read_lenenc_bytes(data, i)?;
            Ok(Datum::Bit(bytes.to_vec()))
        }
        TYPE_VAR_STRING | TYPE_VARCHAR | TYPE_STRING | TYPE_ENUM | TYPE_SET | TYPE_JSON
        | TYPE_GEOMETRY | 0xf9 | 0xfa | 0xfb | 0xfc => {
            Ok(Datum::Bytes(read_lenenc_bytes(data, i)?.to_vec()))
        }
        _ => {
            // Unknown type: the wire value is a length-encoded string.
            Ok(Datum::Bytes(read_lenenc_bytes(data, i)?.to_vec()))
        }
    }
}

fn read_binary_datetime(data: &[u8], i: &mut usize, tp: TimeType) -> Result<Time> {
    let len = usize::from(read_binary_slice(data, i, 1)?[0]);
    let b = read_binary_slice(data, i, len)?;
    let mut time = match len {
        0 => Time::new(0, 0, 0, 0, 0, 0),
        4 | 7 | 11 => {
            let year = u16::from_le_bytes([b[0], b[1]]);
            let mut time = Time::new(year, b[2], b[3], 0, 0, 0);
            if len >= 7 {
                time.hour = u16::from(b[4]);
                time.minute = b[5];
                time.second = b[6];
            }
            if len == 11 {
                time.micro = u32::from_le_bytes(b[7..11].try_into().unwrap());
                time.fsp = if time.micro == 0 { 0 } else { 6 };
            }
            time
        }
        _ => {
            return Err(Error::new(
                ERR_UNKNOWN_ERROR,
                format!("invalid datetime param length {len}"),
            ));
        }
    };
    time.tp = tp;
    Ok(time)
}

fn read_binary_duration(data: &[u8], i: &mut usize) -> Result<Time> {
    let len = usize::from(read_binary_slice(data, i, 1)?[0]);
    let b = read_binary_slice(data, i, len)?;
    if len == 0 {
        return Ok(Time {
            tp: TimeType::Time,
            ..Time::new(0, 0, 0, 0, 0, 0)
        });
    }
    if len != 8 && len != 12 {
        return Err(Error::new(
            ERR_UNKNOWN_ERROR,
            format!("invalid time param length {len}"),
        ));
    }
    let neg = b[0] != 0;
    let days = u32::from_le_bytes(b[1..5].try_into().unwrap());
    let hours = days
        .saturating_mul(24)
        .saturating_add(u32::from(b[5]))
        .min(u32::from(u16::MAX)) as u16;
    let micro = if len == 12 {
        u32::from_le_bytes(b[8..12].try_into().unwrap())
    } else {
        0
    };
    Ok(Time {
        year: 0,
        month: 0,
        day: 0,
        hour: hours,
        minute: b[6],
        second: b[7],
        micro,
        fsp: if micro == 0 { 0 } else { 6 },
        neg,
        tp: TimeType::Time,
    })
}

fn binary_row_packet(row: &[Datum], kinds: &[BinaryColumnKind]) -> Vec<u8> {
    let mut buf = vec![0x00]; // binary row header
    let null_len = (row.len() + 2).div_ceil(8);
    let mut nulls = vec![0u8; null_len];
    for (i, value) in row.iter().enumerate() {
        if value.is_null() {
            let bit = i + 2;
            nulls[bit / 8] |= 1 << (bit % 8);
        }
    }
    buf.extend_from_slice(&nulls);
    for (idx, value) in row.iter().enumerate() {
        if value.is_null() {
            continue;
        }
        let kind = kinds
            .get(idx)
            .copied()
            .unwrap_or(BinaryColumnKind::VarString);
        match kind {
            BinaryColumnKind::LongSigned => {
                let v = value.as_i64().unwrap_or(0);
                buf.extend_from_slice(&v.to_le_bytes());
            }
            BinaryColumnKind::LongUnsigned => {
                let v = match value {
                    Datum::U64(v) => *v,
                    other => other.as_i64().unwrap_or(0) as u64,
                };
                buf.extend_from_slice(&v.to_le_bytes());
            }
            BinaryColumnKind::Double => {
                let v = value.as_f64().unwrap_or(0.0);
                buf.extend_from_slice(&v.to_le_bytes());
            }
            BinaryColumnKind::VarString => {
                write_lenenc_str(&mut buf, &value.as_bytes());
            }
        }
    }
    buf
}

static SCRAMBLE_COUNTER: AtomicU64 = AtomicU64::new(0x9e37_79b9_7f4a_7c15);

/// Generate a fresh nonzero-byte 20-byte scramble for each connection.
fn generate_scramble(connection_id: u32) -> [u8; 20] {
    use std::hash::BuildHasher;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let counter = SCRAMBLE_COUNTER.fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed);
    let seed = nanos
        ^ (u64::from(std::process::id()).rotate_left(32))
        ^ u64::from(connection_id)
        ^ counter;
    let mut state = std::collections::hash_map::RandomState::new().hash_one(seed);
    let mut out = [0u8; 20];
    for slot in &mut out {
        state = splitmix64(state);
        // Printable ASCII, matching MySQL/TiDB's non-NUL salt alphabet.
        *slot = b'!' + (state % 94) as u8;
    }
    out
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = x;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}
