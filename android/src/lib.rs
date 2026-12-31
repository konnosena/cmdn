//! Only the worker threads of the foreground Activity use this bridge.
//! A generation number prevents a stale reader from touching a new connection.
mod screen;
use jni::{
    JNIEnv,
    objects::{JByteArray, JClass},
    sys::{jbyteArray, jint, jlong},
};
use snow::{HandshakeState, TransportState};
use std::sync::Mutex;
enum State {
    Hello(HandshakeState),
    Live(TransportState),
}
static LINK: Mutex<Option<(i64, State)>> = Mutex::new(None);
type Error = Box<dyn std::error::Error>;
fn process(id: i64, op: i32, data: &[u8]) -> Result<Vec<u8>, Error> {
    let mut slot = LINK.lock().map_err(|_| "state")?;
    let mut buffer = vec![0; 65535];
    if op == 0 {
        if data.len() != 32 || slot.is_some() {
            return Err("key or state".into());
        }
        let mut hs = snow::Builder::new("Noise_NNpsk0_25519_ChaChaPoly_SHA256".parse()?)
            .prologue(b"cmdn desktop 2")?
            .psk(0, data.try_into()?)?
            .build_initiator()?;
        let n = hs.write_message(&[], &mut buffer)?;
        *slot = Some((id, State::Hello(hs)));
        buffer.truncate(n);
        return Ok(buffer);
    }
    if slot.as_ref().map(|x| x.0) != Some(id) {
        return Err("stale".into());
    }
    if op == 4 {
        *slot = None;
        return Ok(vec![]);
    }
    if op == 1 {
        let Some((_, State::Hello(mut hs))) = slot.take() else {
            return Err("state".into());
        };
        if hs.read_message(data, &mut buffer)? != 0 {
            return Err("handshake".into());
        }
        let hash = hs.get_handshake_hash().to_vec();
        *slot = Some((id, State::Live(hs.into_transport_mode()?)));
        return Ok(hash);
    }
    let Some((_, State::Live(noise))) = slot.as_mut() else {
        return Err("state".into());
    };
    let n = match op {
        2 => noise.write_message(data, &mut buffer)?,
        3 => noise.read_message(data, &mut buffer)?,
        _ => return Err("operation".into()),
    };
    buffer.truncate(n);
    Ok(buffer)
}

#[test]
fn native_bridge_interoperates_with_desktop() {
    let key = [7u8; 32];
    let mut host = snow::Builder::new("Noise_NNpsk0_25519_ChaChaPoly_SHA256".parse().unwrap())
        .prologue(b"cmdn desktop 2")
        .unwrap()
        .psk(0, &key)
        .unwrap()
        .build_responder()
        .unwrap();
    let mut buffer = [0; 65535];
    let hello = process(1, 0, &key).unwrap();
    host.read_message(&hello, &mut buffer).unwrap();
    let n = host.write_message(&[], &mut buffer).unwrap();
    assert_eq!(
        process(1, 1, &buffer[..n]).unwrap(),
        host.get_handshake_hash()
    );
    let mut host = host.into_transport_mode().unwrap();
    let frame = process(1, 2, b"\x01ready").unwrap();
    let n = host.read_message(&frame, &mut buffer).unwrap();
    assert_eq!(&buffer[..n], b"\x01ready");
    let n = host.write_message(b"\x01verified", &mut buffer).unwrap();
    assert!(process(2, 3, &buffer[..n]).is_err());
    assert_eq!(process(1, 3, &buffer[..n]).unwrap(), b"\x01verified");
    process(1, 4, &[]).unwrap();
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_cmdn_Main_noise(
    mut env: JNIEnv,
    _: JClass,
    id: jlong,
    op: jint,
    input: JByteArray,
) -> jbyteArray {
    let run = || -> Result<_, Error> {
        let bytes = env.convert_byte_array(input)?;
        Ok(env
            .byte_array_from_slice(&process(id, op, &bytes)?)?
            .into_raw())
    };
    run().unwrap_or_else(|_| {
        let _ = env.throw_new("java/io/IOException", "暗号通信を確認できません。");
        std::ptr::null_mut()
    })
}
