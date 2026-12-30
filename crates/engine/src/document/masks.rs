//! Private evidence for flattened design layers. The compact payload never
//! enters the printer stream, standalone template or engine stdout.
use crate::engine::protocol::MAX_MASK_BYTES;
use anyhow::{ensure, Context, Result};
use labelize::job::coverage::{SymbolId, SymbolIntent, SymbolMask};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    object: usize,
    reversed: bool,
    quiet: Option<[i64; 4]>,
    body: ([i64; 4], usize),
    caption: Option<([i64; 4], usize)>,
}

pub(super) fn encode(intents: &[SymbolIntent]) -> Result<Vec<u8>> {
    let shape = |m: &SymbolMask| (m.bounds(), m.bits().len());
    let headers: Vec<_> = intents
        .iter()
        .map(|m| Header {
            object: m.id.source,
            reversed: m.reversed,
            quiet: m.quiet,
            body: shape(&m.body),
            caption: m.caption.as_ref().map(shape),
        })
        .collect();
    let mut data = serde_json::to_vec(&headers)?;
    data.push(b'\n');
    for symbol in intents {
        for mask in std::iter::once(&symbol.body).chain(&symbol.caption) {
            ensure!(
                mask.bits().len() <= MAX_MASK_BYTES.saturating_sub(data.len()),
                "Symbol masks exceed the job budget"
            );
            data.extend_from_slice(mask.bits());
        }
    }
    Ok(data)
}

pub(super) fn decode(data: &[u8]) -> Result<Vec<SymbolIntent>> {
    ensure!(
        data.len() <= MAX_MASK_BYTES,
        "Symbol masks exceed the job budget"
    );
    let mut split = data.splitn(2, |b| *b == b'\n');
    let meta = split.next().context("Missing mask header")?;
    ensure!(meta.len() <= 64 * 1024, "Oversized mask header");
    let headers: Vec<Header> = serde_json::from_slice(meta)?;
    ensure!(headers.len() <= 100, "Too many symbol masks");
    let mut payload = split.next().context("Missing mask data")?;
    let mut out = Vec::new();
    let mut previous = 0;
    for h in headers {
        ensure!(h.object > previous && h.object <= 100, "Invalid mask order");
        previous = h.object;
        let mut mask = |(b, n): ([i64; 4], usize)| -> Result<SymbolMask> {
            let bits = payload.get(..n).context("Truncated mask")?;
            payload = &payload[n..];
            Ok(SymbolMask::from_bits(b, bits.to_vec())?)
        };
        let mut symbol = SymbolIntent::new(SymbolId::single(h.object), mask(h.body)?);
        symbol.quiet = h.quiet;
        symbol.reversed = h.reversed;
        symbol.caption = h.caption.map(mask).transpose()?;
        out.push(symbol);
    }
    ensure!(payload.is_empty(), "Unexpected trailing mask data");
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strict_round_trip() -> Result<()> {
        let mut m = SymbolIntent::new(
            SymbolId::single(19),
            SymbolMask::from_bits([-5, 0, 3, 1], vec![10])?,
        );
        m.caption = Some(SymbolMask::from_bits([0, 3, 3, 4], vec![0xe0])?);
        m.reversed = true;
        m.quiet = Some([-8, -3, 6, 4]);
        let data = encode(&[m])?;
        assert_eq!(encode(&decode(&data)?)?, data);
        for n in 0..data.len() {
            assert!(decode(&data[..n]).is_err());
        }
        assert!(decode(&[&data[..], &[0]].concat()).is_err());
        assert!(decode(&encode(&[])?)?.is_empty());
        Ok(())
    }
}
