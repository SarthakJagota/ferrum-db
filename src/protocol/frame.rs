/// An owned RESP2 value. Null and empty collections have distinct wire forms.
#[derive(Debug, PartialEq, Eq)]
pub enum Frame {
    SimpleString(String),
    Error(String),
    Integer(i64),
    BulkString(Vec<u8>),
    Array(Vec<Frame>),
    NullBulkString,
    NullArray,
}
