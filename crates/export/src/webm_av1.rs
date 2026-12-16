//! WebM with AV1 video (`V_AV1`, CodecPrivate = the `av1C` record, per the AV1-in-Matroska
//! codec mapping) and Opus audio. Frames are rendered in parallel batches and encoded in order
//! (AV1 inter frames reference the previous frame); each batch becomes one Cluster whose
//! SimpleBlocks carry the key-frame flag only on AV1 key frames (the Cues-less layout of the
//! VP9 writer: players seek by scanning clusters).

use std::io::Write;

use effectcraft_project::Comp;
use effectcraft_project::render_queue::Channels;
use effectcraft_time::Tick;

use crate::encode::VideoEncoder;
use crate::pipeline::Stage;
use crate::webm::{CLUSTER, OpusTrack, el, el_sint, el_uint, finish_segment, frame_ms, video_track, vint, webm_head};
use crate::{Cx, Report, Result, State, batch_size, io, wants_audio};

struct Block {
    ms: i64,
    track: u64,
    key: bool,
    data: Vec<u8>,
    /// `DiscardPadding` in nanoseconds for a BlockGroup audio packet (its padded tail);
    /// `None` writes a SimpleBlock.
    discard_ns: Option<i64>,
}

fn cluster(blocks: &mut [Block]) -> Vec<u8> {
    blocks.sort_by_key(|b| (b.ms, b.track));
    let base = blocks.first().map_or(0, |b| b.ms);
    let mut body = vec![];
    el_uint(&mut body, 0xE7, base.max(0) as u64);
    for b in blocks.iter() {
        let rel = (b.ms - base).clamp(i16::MIN as i64, i16::MAX as i64) as i16;
        let mut p = vint(b.track);
        p.extend_from_slice(&rel.to_be_bytes());
        match b.discard_ns {
            None => {
                p.push(if b.key { 0x80 } else { 0x00 });
                p.extend_from_slice(&b.data);
                el(&mut body, 0xA3, &p);
            }
            // A SimpleBlock cannot carry DiscardPadding, so the padded final audio packet
            // goes out as a BlockGroup: Block, then DiscardPadding (RFC 9559 section
            // 5.1.3.5.7). A Block's flags byte is reserved, so it stays 0x00 even for a key
            // frame: only a SimpleBlock carries the key-frame bit (sections 10.1-10.2).
            Some(ns) => {
                p.push(0x00);
                p.extend_from_slice(&b.data);
                let mut g = vec![];
                el(&mut g, 0xA1, &p);
                el_sint(&mut g, 0x75A2, ns);
                el(&mut body, 0xA0, &g);
            }
        }
    }
    let mut out = vec![];
    el(&mut out, CLUSTER, &body);
    out
}

pub(crate) async fn webm_av1(job: &Cx<'_>, comp: &Comp, w: u32, h: u32, st: &mut State<'_>) -> Result<Report> {
    matroska_av1(job, comp, w, h, st, "webm").await
}

pub(crate) async fn mkv_av1(job: &Cx<'_>, comp: &Comp, w: u32, h: u32, st: &mut State<'_>) -> Result<Report> {
    matroska_av1(job, comp, w, h, st, "matroska").await
}

async fn matroska_av1(job: &Cx<'_>, comp: &Comp, w: u32, h: u32, st: &mut State<'_>, doc_type: &str) -> Result<Report> {
    let rate = job.settings.rate(comp);
    let codes = crate::encode::output_codes(&job.project.settings, job.output.channels);
    let mut venc = crate::hevc_av1::Av1::new(w, h, rate, job.output, codes)?;
    let with_audio = wants_audio(job);
    let (span_start, span_end) = job.settings.span(comp);
    let mut audio = OpusTrack::new(job, with_audio, span_start)?;
    let total = st.total;
    let frame_ms = |k: u64| frame_ms(rate, k);
    let duration_ms = frame_ms(total) as f64;

    let path = job.place(job.path, 1);
    // Each write is timed before its error is passed on: a failed export's line keeps the time.
    let mut file = job.timed(Stage::Write, || job.create(&path))?;
    let v = video_track("V_AV1", Some(&venc.av1c()), rate, w, h, false);
    let (head, size_pos, seg_start) = webm_head(doc_type, duration_ms, &v, &audio);
    job.timed(Stage::Write, || file.write_all(&head).map_err(io))?;
    let mut seg_len = head.len() as u64 - seg_start;

    let mut audio_until = |until: Tick, blocks: &mut Vec<Block>, finish: bool| {
        audio.until(job, until, finish, |ms, data, discard_ns| blocks.push(Block { ms, track: 2, key: true, data, discard_ns }))
    };

    let batch = batch_size();
    let mut i = 0;
    let flush_blocks = |blocks: &mut Vec<Block>, file: &mut crate::out::Out, seg_len: &mut u64| -> Result<()> {
        if !blocks.is_empty() {
            let c = cluster(blocks);
            file.write_all(&c).map_err(io)?;
            *seg_len += c.len() as u64;
            blocks.clear();
        }
        Ok(())
    };
    let mut blocks = vec![];
    while i < total {
        let end = (i + batch).min(total);
        // RGB, or the alpha matte alone (Channels: Alpha); AV1 in WebM carries no alpha track.
        let channels = if job.output.channels == Channels::Alpha { Channels::Alpha } else { Channels::Rgb };
        let frames: Vec<Vec<u8>> = job.frames(comp, (i..end).collect(), |_, img| job.pixels(&img, comp, channels, w, h)).await;
        for (j, px) in frames.iter().enumerate() {
            let k = i + j as u64;
            for p in job.timed(Stage::Encode, || venc.encode(px, k))? {
                blocks.push(Block { ms: frame_ms(k), track: 1, key: p.key, data: p.data, discard_ns: None });
            }
        }
        let t_end = if end >= total { span_end } else { job.settings.frame_time(comp, end) };
        job.timed_if(with_audio, Stage::Audio, || audio_until(t_end, &mut blocks, end >= total))?;
        job.timed(Stage::Write, || flush_blocks(&mut blocks, &mut file, &mut seg_len))?;
        st.advance(end - i)?;
        i = end;
    }
    if total == 0 {
        job.timed_if(with_audio, Stage::Audio, || audio_until(span_end, &mut blocks, true))?;
        job.timed(Stage::Write, || flush_blocks(&mut blocks, &mut file, &mut seg_len))?;
    }
    let bytes = finish_segment(job, file, size_pos, seg_len)?;
    Ok(Report { path, frames: 0, width: w, height: h, seconds: 0.0, bytes, audio: with_audio, log: None, overflow: vec![], timing: Default::default() })
}

#[cfg(test)]
mod tests {
    use effectcraft_project::render_queue::OutputFormat;

    #[test]
    fn mkv_av1_format_metadata() {
        assert_eq!(OutputFormat::Mkv.extension(), "mkv");
        assert_eq!(OutputFormat::from_name("mkv"), Some(OutputFormat::Mkv));
        assert_eq!(OutputFormat::from_name(OutputFormat::Mkv.label()), Some(OutputFormat::Mkv));
        assert!(OutputFormat::Mkv.is_movie());
        assert!(OutputFormat::Mkv.supports_audio());
        assert!(!OutputFormat::Mkv.supports_alpha());
    }
}
