//! Minimal AV1 bitstream helpers: OBU iteration and enough sequence-header
//! parsing to build the `av1C` configuration record decoders need.

pub const OBU_SEQUENCE_HEADER: u8 = 1;
pub const OBU_TEMPORAL_DELIMITER: u8 = 2;
pub const OBU_PADDING: u8 = 15;

#[derive(Debug, Clone, Copy)]
pub struct Obu<'a> {
    pub obu_type: u8,
    /// The complete OBU including its header and size field.
    pub raw: &'a [u8],
    /// The OBU payload.
    pub payload: &'a [u8],
}

fn leb128(data: &[u8]) -> Option<(u64, usize)> {
    let mut value = 0u64;
    for i in 0..8 {
        let b = *data.get(i)?;
        value |= ((b & 0x7F) as u64) << (i * 7);
        if b & 0x80 == 0 {
            return Some((value, i + 1));
        }
    }
    None
}

/// Iterate OBUs of a low-overhead (size-delimited) AV1 stream.
pub fn obus(mut data: &[u8]) -> impl Iterator<Item = Obu<'_>> {
    std::iter::from_fn(move || {
        let header = *data.first()?;
        let obu_type = (header >> 3) & 0xF;
        let ext = header & 0x04 != 0;
        let has_size = header & 0x02 != 0;
        let mut off = 1 + ext as usize;
        let size = if has_size {
            let (s, n) = leb128(data.get(off..)?)?;
            off += n;
            s as usize
        } else {
            data.len().checked_sub(off)?
        };
        let end = off.checked_add(size).filter(|&e| e <= data.len())?;
        let obu = Obu {
            obu_type,
            raw: &data[..end],
            payload: &data[off..end],
        };
        data = &data[end..];
        Some(obu)
    })
}

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn f(&mut self, n: u32) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            let byte = *self.data.get(self.pos / 8)?;
            v = (v << 1) | ((byte >> (7 - self.pos % 8)) & 1) as u32;
            self.pos += 1;
        }
        Some(v)
    }
    fn flag(&mut self) -> Option<bool> {
        self.f(1).map(|b| b == 1)
    }
    fn uvlc(&mut self) -> Option<u32> {
        let mut leading = 0;
        while !self.flag()? {
            leading += 1;
            if leading >= 32 {
                return Some(u32::MAX);
            }
        }
        Some(self.f(leading)? + (1u32 << leading) - 1)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SequenceHeader {
    pub profile: u8,
    pub level: u8,
    pub tier: u8,
    pub high_bitdepth: bool,
    pub twelve_bit: bool,
    pub monochrome: bool,
    pub subsampling_x: bool,
    pub subsampling_y: bool,
    pub chroma_sample_position: u8,
    pub max_width: u32,
    pub max_height: u32,
}

/// Parse a sequence header OBU payload (AV1 spec §5.5).
pub fn parse_sequence_header(payload: &[u8]) -> Option<SequenceHeader> {
    let mut b = Bits {
        data: payload,
        pos: 0,
    };
    let profile = b.f(3)? as u8;
    let _still_picture = b.flag()?;
    let reduced = b.flag()?;
    let (level, tier);
    if reduced {
        level = b.f(5)? as u8;
        tier = 0;
    } else {
        let timing_info_present = b.flag()?;
        let mut decoder_model_info_present = false;
        let mut buffer_delay_length = 0;
        if timing_info_present {
            b.f(32)?; // num_units_in_display_tick
            b.f(32)?; // time_scale
            if b.flag()? {
                b.uvlc()?; // num_ticks_per_picture_minus_1
            }
            decoder_model_info_present = b.flag()?;
            if decoder_model_info_present {
                buffer_delay_length = b.f(5)? + 1;
                b.f(32)?; // num_units_in_decoding_tick
                b.f(5)?; // buffer_removal_time_length_minus_1
                b.f(5)?; // frame_presentation_time_length_minus_1
            }
        }
        let initial_display_delay_present = b.flag()?;
        let op_count = b.f(5)? + 1;
        let (mut level0, mut tier0) = (0u8, 0u8);
        for i in 0..op_count {
            b.f(12)?; // operating_point_idc
            let lvl = b.f(5)? as u8;
            let t = if lvl > 7 { b.f(1)? as u8 } else { 0 };
            if i == 0 {
                level0 = lvl;
                tier0 = t;
            }
            if decoder_model_info_present && b.flag()? {
                b.f(buffer_delay_length)?; // decoder_buffer_delay
                b.f(buffer_delay_length)?; // encoder_buffer_delay
                b.f(1)?; // low_delay_mode_flag
            }
            if initial_display_delay_present && b.flag()? {
                b.f(4)?;
            }
        }
        level = level0;
        tier = tier0;
    }
    let wbits = b.f(4)? + 1;
    let hbits = b.f(4)? + 1;
    let max_width = b.f(wbits)? + 1;
    let max_height = b.f(hbits)? + 1;
    if !reduced && b.flag()? {
        // frame_id_numbers_present
        b.f(4)?;
        b.f(3)?;
    }
    b.f(3)?; // use_128x128_superblock, enable_filter_intra, enable_intra_edge_filter
    if !reduced {
        b.f(4)?; // interintra_compound, masked_compound, warped_motion, dual_filter
        let order_hint = b.flag()?;
        if order_hint {
            b.f(2)?; // jnt_comp, ref_frame_mvs
        }
        let choose_sct = b.flag()?;
        let force_sct = if choose_sct { 2 } else { b.f(1)? };
        if force_sct > 0 && !b.flag()? {
            b.f(1)?; // seq_force_integer_mv
        }
        if order_hint {
            b.f(3)?;
        }
    }
    b.f(3)?; // enable_superres, enable_cdef, enable_restoration

    // color_config()
    let high_bitdepth = b.flag()?;
    let twelve_bit = profile == 2 && high_bitdepth && b.flag()?;
    let monochrome = profile != 1 && b.flag()?;
    let (mut primaries, mut transfer, mut matrix) = (2, 2, 2);
    if b.flag()? {
        primaries = b.f(8)?;
        transfer = b.f(8)?;
        matrix = b.f(8)?;
    }
    let (ssx, ssy, mut csp) = if monochrome {
        b.f(1)?;
        (true, true, 0)
    } else if primaries == 1 && transfer == 13 && matrix == 0 {
        (false, false, 0)
    } else {
        b.f(1)?; // color_range
        match profile {
            0 => (true, true, 0),
            1 => (false, false, 0),
            _ if twelve_bit => {
                let x = b.flag()?;
                let y = x && b.flag()?;
                (x, y, 0)
            }
            _ => (true, false, 0),
        }
    };
    if !monochrome && ssx && ssy && !(primaries == 1 && transfer == 13 && matrix == 0) {
        csp = b.f(2)? as u8;
    }
    Some(SequenceHeader {
        profile,
        level,
        tier,
        high_bitdepth,
        twelve_bit,
        monochrome,
        subsampling_x: ssx,
        subsampling_y: ssy,
        chroma_sample_position: csp,
        max_width,
        max_height,
    })
}

/// AV1CodecConfigurationRecord (`av1C` box contents) with the sequence header OBU attached.
pub fn av1c(seq: &SequenceHeader, sequence_header_obu: &[u8]) -> Vec<u8> {
    let mut out = vec![
        0x81,
        (seq.profile << 5) | (seq.level & 0x1F),
        (seq.tier << 7)
            | ((seq.high_bitdepth as u8) << 6)
            | ((seq.twelve_bit as u8) << 5)
            | ((seq.monochrome as u8) << 4)
            | ((seq.subsampling_x as u8) << 3)
            | ((seq.subsampling_y as u8) << 2)
            | seq.chroma_sample_position,
        0,
    ];
    out.extend_from_slice(sequence_header_obu);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sequence_header() {
        // Sequence header OBU from a 1920x1080 8-bit 4:2:0 main-profile SVT-AV1 stream.
        let obu = [
            0x0a, 0x0b, 0x00, 0x00, 0x00, 0x4a, 0xab, 0xbf, 0xc3, 0x71, 0x2b, 0xe4, 0x01,
        ];
        let o = obus(&obu).next().unwrap();
        assert_eq!(o.obu_type, OBU_SEQUENCE_HEADER);
        let seq = parse_sequence_header(o.payload).unwrap();
        assert_eq!(seq.profile, 0);
        assert_eq!((seq.max_width, seq.max_height), (1920, 1080));
        assert!(!seq.high_bitdepth && seq.subsampling_x && seq.subsampling_y);
        let c = av1c(&seq, o.raw);
        assert_eq!(c[0], 0x81);
        assert_eq!(&c[4..], &obu[..]);
    }

    #[test]
    fn iterates_obus() {
        // temporal delimiter (size 0) + padding OBU of 2 bytes
        let data = [0x12, 0x00, 0x7a, 0x02, 0xaa, 0xbb];
        let v: Vec<u8> = obus(&data).map(|o| o.obu_type).collect();
        assert_eq!(v, vec![OBU_TEMPORAL_DELIMITER, OBU_PADDING]);
    }
}
