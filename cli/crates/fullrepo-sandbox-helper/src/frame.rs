//! Frames of the egress bridge between the helper in a workspace and the runner, over the standard
//! input and output of one `docker exec`: `[kind u8][connection u32][length u32][payload]`, big endian.

use std::io::{self, Read, Write};

pub const MAX_PAYLOAD: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    /// Helper: listening; payload: the port as u16.
    Ready = 1,
    /// Helper: a program asked for `host:port`.
    Open = 2,
    /// Runner: connected.
    Opened = 3,
    /// Runner: not allowed or not reachable; payload: the reason.
    Refused = 4,
    Data = 5,
    /// Either side: the connection ended.
    Close = 6,
}

impl Kind {
    fn from(byte: u8) -> io::Result<Self> {
        Ok(match byte {
            1 => Self::Ready,
            2 => Self::Open,
            3 => Self::Opened,
            4 => Self::Refused,
            5 => Self::Data,
            6 => Self::Close,
            _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "unknown frame")),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub kind: Kind,
    pub connection: u32,
    pub payload: Vec<u8>,
}

impl Frame {
    pub fn new(kind: Kind, connection: u32, payload: impl Into<Vec<u8>>) -> Self {
        Self {
            kind,
            connection,
            payload: payload.into(),
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(9 + self.payload.len());
        bytes.push(self.kind as u8);
        bytes.extend_from_slice(&self.connection.to_be_bytes());
        bytes.extend_from_slice(&(self.payload.len() as u32).to_be_bytes());
        bytes.extend_from_slice(&self.payload);
        bytes
    }

    pub fn write(&self, out: &mut impl Write) -> io::Result<()> {
        out.write_all(&self.encode())?;
        out.flush()
    }

    /// The next frame; `None` at the end of the stream.
    pub fn read(input: &mut impl Read) -> io::Result<Option<Self>> {
        let mut head = [0u8; 9];
        match input.read_exact(&mut head[..1]) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(error) => return Err(error),
        }
        input.read_exact(&mut head[1..])?;
        let (kind, connection, length) = Self::head(&head)?;
        let mut payload = vec![0; length];
        input.read_exact(&mut payload)?;
        Ok(Some(Self::new(kind, connection, payload)))
    }

    /// Kind, connection and payload length of a 9-byte header.
    pub fn head(head: &[u8; 9]) -> io::Result<(Kind, u32, usize)> {
        let kind = Kind::from(head[0])?;
        let connection = u32::from_be_bytes(head[1..5].try_into().unwrap());
        let length = u32::from_be_bytes(head[5..9].try_into().unwrap()) as usize;
        if length > MAX_PAYLOAD {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "frame too large",
            ));
        }
        Ok((kind, connection, length))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip_and_oversized_ones_are_refused() {
        let frames = [
            Frame::new(Kind::Ready, 0, 3128u16.to_be_bytes().to_vec()),
            Frame::new(Kind::Open, 7, b"pypi.org:443".to_vec()),
            Frame::new(Kind::Data, 7, vec![0; MAX_PAYLOAD]),
            Frame::new(Kind::Close, 7, vec![]),
        ];
        let mut bytes = Vec::new();
        for frame in &frames {
            frame.write(&mut bytes).unwrap();
        }
        let mut input = &bytes[..];
        for frame in &frames {
            assert_eq!(Frame::read(&mut input).unwrap().as_ref(), Some(frame));
        }
        assert_eq!(Frame::read(&mut input).unwrap(), None);
        let mut big = Frame::new(Kind::Data, 1, vec![]).encode();
        big[5..9].copy_from_slice(&((MAX_PAYLOAD + 1) as u32).to_be_bytes());
        assert!(Frame::read(&mut &big[..]).is_err());
        assert!(Frame::read(&mut &[9u8, 0, 0, 0, 0, 0, 0, 0, 0][..]).is_err());
    }
}
