//! Decoded-frame types shared by both preview paths, plus the
//! linked-libav decoder (feature `libav`).
//!
//! The GUI preview seam is "give me the frame of media X at source
//! time T": without `libav` the app extracts a PNG via the ffmpeg
//! subprocess (see strandcut-app::preview); with `libav`,
//! [`LibavDecoder`] decodes in-process and hands back RGBA pixels
//! ready for display, and resampled audio for playback. Export still
//! uses the ffmpeg subprocess in both builds (spec P0 scope).

/// One decoded video frame, RGBA8 packed, row-major, no padding.
#[derive(Debug, Clone, PartialEq)]
pub struct RgbaFrame {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
    /// Presentation time inside the source file, seconds.
    pub pts_secs: f64,
}

impl RgbaFrame {
    /// RGBA pixel at (x, y); panics out of bounds like slice indexing.
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * self.width + x) * 4) as usize;
        [
            self.data[i],
            self.data[i + 1],
            self.data[i + 2],
            self.data[i + 3],
        ]
    }
}

/// One chunk of decoded audio, interleaved f32 samples resampled to
/// the requested output rate/channel count.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioChunk {
    pub sample_rate: u32,
    pub channels: u16,
    pub samples: Vec<f32>,
    /// Presentation time of the first sample inside the source, secs.
    pub pts_secs: f64,
}

impl AudioChunk {
    pub fn duration_secs(&self) -> f64 {
        if self.sample_rate == 0 || self.channels == 0 {
            return 0.0;
        }
        self.samples.len() as f64 / (self.sample_rate as f64 * self.channels as f64)
    }
}

/// Longest edge of a decoded preview frame (matches the subprocess
/// extraction cap so both paths look the same).
pub const PREVIEW_MAX_WIDTH: u32 = 960;

/// Output size for a preview frame: cap width, keep aspect, even
/// height (some scalers/codecs dislike odd dimensions).
pub fn preview_dimensions(width: u32, height: u32) -> (u32, u32) {
    if width == 0 || height == 0 {
        return (width, height);
    }
    if width <= PREVIEW_MAX_WIDTH {
        return (width, height);
    }
    let scaled_h = (height as u64 * PREVIEW_MAX_WIDTH as u64 / width as u64) as u32;
    (PREVIEW_MAX_WIDTH, scaled_h.max(2) & !1)
}

#[cfg(feature = "libav")]
mod libav {
    use std::collections::VecDeque;
    use std::path::Path;
    use std::sync::Once;

    use ffmpeg_the_third as ff;

    use super::{preview_dimensions, AudioChunk, RgbaFrame};
    use crate::{MediaInfo, ProbeError};
    use strandcut_core::MediaKind;

    static INIT: Once = Once::new();

    fn init() {
        INIT.call_once(|| {
            let _ = ff::init();
        });
    }

    /// AVERROR(EAGAIN) surfaces as Error::Other with the raw errno;
    /// EAGAIN is 11 on Linux and in the MSVC/MinGW errno headers.
    const EAGAIN: i32 = 11;

    fn err(context: &str, e: ff::Error) -> String {
        format!("{context}: {e}")
    }

    /// Probe via linked libavformat (no ffprobe subprocess). Same
    /// [`MediaInfo`] shape and image heuristic as the ffprobe path.
    pub fn probe_file_libav(path: &Path) -> Result<MediaInfo, ProbeError> {
        init();
        let ictx = ff::format::input(path)
            .map_err(|e| ProbeError::Failed(format!("libav open {}: {e}", path.display())))?;
        let mut video: Option<(u32, u32, Option<f64>)> = None;
        let mut has_audio = false;
        for stream in ictx.streams() {
            match stream.parameters().medium() {
                ff::media::Type::Video if video.is_none() => {
                    // Attached pictures (cover art) report as video;
                    // width/height still describe the image, which is
                    // what the import path wants either way.
                    let params = stream.parameters();
                    let (w, h) = unsafe {
                        (
                            (*params.as_ptr()).width.max(0) as u32,
                            (*params.as_ptr()).height.max(0) as u32,
                        )
                    };
                    let fps = {
                        let rate = stream.avg_frame_rate();
                        if rate.denominator() > 0 && rate.numerator() > 0 {
                            Some(rate.numerator() as f64 / rate.denominator() as f64)
                        } else {
                            None
                        }
                    };
                    video = Some((w, h, fps));
                }
                ff::media::Type::Audio => has_audio = true,
                _ => {}
            }
        }
        let duration_secs = if ictx.duration() > 0 {
            Some(ictx.duration() as f64 / ff::ffi::AV_TIME_BASE as f64)
        } else {
            None
        };
        let kind = if video.is_some() {
            if !has_audio && duration_secs.map(|d| d < 0.1).unwrap_or(false) {
                MediaKind::Image
            } else {
                MediaKind::Video
            }
        } else {
            MediaKind::Audio
        };
        Ok(MediaInfo {
            kind,
            duration_secs,
            width: video.map(|v| v.0).filter(|w| *w > 0),
            height: video.map(|v| v.1).filter(|h| *h > 0),
            fps: video.and_then(|v| v.2),
            has_video: video.is_some(),
            has_audio,
        })
    }

    struct VideoStream {
        index: usize,
        time_base: ff::Rational,
        decoder: ff::codec::decoder::Video,
        scaler: Option<(
            u32,
            u32,
            u32,
            u32,
            ff::format::Pixel,
            ff::software::scaling::Context,
        )>,
    }

    struct AudioStream {
        index: usize,
        time_base: ff::Rational,
        decoder: ff::codec::decoder::Audio,
        resampler: Option<ff::software::resampling::Context>,
        resample_key: Option<(ff::format::Sample, u32, u16, u32, u16)>,
        /// Learned rate/channels, used when a decoded frame
        /// reports rate 0 / empty layout (some streams/codecs do
        /// this for early frames); resampler creation would
        /// otherwise fail on an invalid input rate.
        fallback_rate: u32,
        fallback_channels: u16,
    }

    /// In-process decoder for one media file: best video + best audio
    /// stream, packet pump feeding both, frame-exact seek.
    ///
    /// Single-stream-pair P0 decoder (the spec's decoder pool grows
    /// from this when multi-track compositing lands). Not Sync; the
    /// GUI owns one per playing/previewed clip.
    pub struct LibavDecoder {
        ictx: ff::format::context::Input,
        video: Option<VideoStream>,
        audio: Option<AudioStream>,
        video_queue: VecDeque<RgbaFrame>,
        audio_queue: VecDeque<AudioChunk>,
        /// Output format audio chunks are resampled to.
        audio_out_rate: u32,
        audio_out_channels: u16,
        /// Contain-box for decoded video frames; `None` = preview
        /// cap (960 wide). Export sets the canvas size so a 4K
        /// source is scaled once by swscale, not again by the
        /// compositor. Never upscales.
        video_max_box: Option<(u32, u32)>,
        /// Drop decoded video/audio instead of queueing (export
        /// reads the two paths with separate decoder instances so
        /// neither queue grows unboundedly).
        want_video: bool,
        want_audio: bool,
        eof: bool,
        flushed: bool,
    }

    impl LibavDecoder {
        pub fn open(path: &Path) -> Result<Self, String> {
            init();
            let ictx = ff::format::input(path)
                .map_err(|e| err(&format!("libav open {}", path.display()), e))?;
            let video = match ictx.streams().best(ff::media::Type::Video) {
                Some(stream) => {
                    let index = stream.index();
                    let time_base = stream.time_base();
                    let context = ff::codec::context::Context::from_parameters(stream.parameters())
                        .map_err(|e| err("video codec context", e))?;
                    // FFmpeg's native VP9 decoder silently drops
                    // the alpha plane of yuva420p WebM (background-
                    // removal output would composite as opaque);
                    // libvpx-vp9 exposes it. Fall back to the
                    // default decoder when libvpx is unavailable.
                    let decoder = if context.id() == ff::codec::Id::VP9 {
                        match ff::codec::decoder::find_by_name("libvpx-vp9") {
                            Some(codec) => context
                                .decoder()
                                .open_as(codec)
                                .and_then(|opened| opened.video()),
                            None => context.decoder().video(),
                        }
                    } else {
                        context.decoder().video()
                    }
                    .map_err(|e| err("open video decoder", e))?;
                    Some(VideoStream {
                        index,
                        time_base,
                        decoder,
                        scaler: None,
                    })
                }
                None => None,
            };
            let audio = match ictx.streams().best(ff::media::Type::Audio) {
                Some(stream) => {
                    let index = stream.index();
                    let time_base = stream.time_base();
                    let context = ff::codec::context::Context::from_parameters(stream.parameters())
                        .map_err(|e| err("audio codec context", e))?;
                    let decoder = context
                        .decoder()
                        .audio()
                        .map_err(|e| err("open audio decoder", e))?;
                    // Rate/channels are learned from the first
                    // decoded frame (see drain_audio + priming in
                    // open); individual frames may report rate 0
                    // / empty layout.
                    let fallback_rate = decoder.rate();
                    let fallback_channels =
                        decoder.ch_layout().channels().clamp(1, u16::MAX as u32) as u16;
                    Some(AudioStream {
                        index,
                        time_base,
                        decoder,
                        resampler: None,
                        resample_key: None,
                        fallback_rate,
                        fallback_channels,
                    })
                }
                None => None,
            };
            if video.is_none() && audio.is_none() {
                return Err(format!("no decodable streams in {}", path.display()));
            }
            let mut decoder = LibavDecoder {
                ictx,
                video,
                audio,
                video_queue: VecDeque::new(),
                audio_queue: VecDeque::new(),
                audio_out_rate: 48_000,
                audio_out_channels: 2,
                video_max_box: None,
                want_video: true,
                want_audio: true,
                eof: false,
                flushed: false,
            };
            // Prime: decode until the first audio chunk so the
            // stream's rate/channels are learned early. Queued
            // frames/chunks are kept, so sequential decoding is
            // unaffected; the packet cap bounds priming on
            // audio-less/late-audio files.
            if decoder.audio.is_some() {
                for _ in 0..512 {
                    if !decoder.audio_queue.is_empty() || decoder.video_queue.len() > 32 {
                        break;
                    }
                    match decoder.pump() {
                        Ok(true) => {}
                        _ => break,
                    }
                }
            }
            Ok(decoder)
        }

        pub fn has_video(&self) -> bool {
            self.video.is_some()
        }

        pub fn has_audio(&self) -> bool {
            self.audio.is_some()
        }

        pub fn duration_secs(&self) -> Option<f64> {
            if self.ictx.duration() > 0 {
                Some(self.ictx.duration() as f64 / ff::ffi::AV_TIME_BASE as f64)
            } else {
                None
            }
        }

        /// Audio chunks come out resampled to this rate/channels
        /// (default 48kHz stereo f32, matching the cpal output).
        pub fn set_audio_output(&mut self, sample_rate: u32, channels: u16) {
            self.audio_out_rate = sample_rate;
            self.audio_out_channels = channels;
            if let Some(audio) = &mut self.audio {
                audio.resampler = None;
                audio.resample_key = None;
            }
        }

        /// Contain-box for decoded frames (see `video_max_box`).
        /// Call before decoding; already-queued frames keep the
        /// old size.
        pub fn set_video_max_box(&mut self, width: u32, height: u32) {
            self.video_max_box = Some((width, height));
            if let Some(video) = &mut self.video {
                video.scaler = None;
            }
        }

        /// Enable/disable queueing decoded video / audio.
        pub fn set_want_video(&mut self, want: bool) {
            self.want_video = want;
            if !want {
                self.video_queue.clear();
            }
        }

        pub fn set_want_audio(&mut self, want: bool) {
            self.want_audio = want;
            if !want {
                self.audio_queue.clear();
            }
        }

        /// Seek so the next decoded frames start at/before `secs`;
        /// callers discard frames with pts < target for frame-exact
        /// positioning (see [`Self::frame_at`]).
        pub fn seek_to(&mut self, secs: f64) -> Result<(), String> {
            let ts = (secs.max(0.0) * ff::ffi::AV_TIME_BASE as f64) as i64;
            self.ictx
                .seek(ts, ..=ts)
                .map_err(|e| err("libav seek", e))?;
            if let Some(video) = &mut self.video {
                video.decoder.flush();
            }
            if let Some(audio) = &mut self.audio {
                audio.decoder.flush();
                audio.resampler = None;
                audio.resample_key = None;
            }
            self.video_queue.clear();
            self.audio_queue.clear();
            self.eof = false;
            self.flushed = false;
            Ok(())
        }

        /// Frame-exact still: seek, then decode forward discarding
        /// frames before `secs`, return the first frame at/after it
        /// (or the last frame before EOF).
        pub fn frame_at(&mut self, secs: f64) -> Result<Option<RgbaFrame>, String> {
            if self.video.is_none() {
                return Ok(None);
            }
            self.seek_to(secs)?;
            let mut last: Option<RgbaFrame> = None;
            while let Some(frame) = self.next_video_frame()? {
                if frame.pts_secs >= secs - 1e-6 {
                    return Ok(Some(frame));
                }
                last = Some(frame);
            }
            Ok(last)
        }

        /// Next decoded video frame in presentation order.
        pub fn next_video_frame(&mut self) -> Result<Option<RgbaFrame>, String> {
            while self.video_queue.is_empty() {
                if !self.pump()? {
                    break;
                }
            }
            Ok(self.video_queue.pop_front())
        }

        /// Next decoded+resampled audio chunk in presentation order.
        pub fn next_audio_chunk(&mut self) -> Result<Option<AudioChunk>, String> {
            while self.audio_queue.is_empty() {
                if !self.pump()? {
                    break;
                }
            }
            Ok(self.audio_queue.pop_front())
        }

        /// Decode-thread API: read and decode ONE packet (or flush
        /// at EOF), queueing whatever frames/chunks it yields.
        /// Returns false when the stream is fully drained. The
        /// decode thread interleaves `pump_once` with draining
        /// [`Self::take_video_frame`] / [`Self::take_audio_chunk`]
        /// so neither queue grows unboundedly while the other
        /// side blocks on a full channel (backpressure).
        pub fn pump_once(&mut self) -> Result<bool, String> {
            self.pump()
        }

        /// Take an already-decoded video frame without pumping.
        pub fn take_video_frame(&mut self) -> Option<RgbaFrame> {
            self.video_queue.pop_front()
        }

        /// Take an already-decoded audio chunk without pumping.
        pub fn take_audio_chunk(&mut self) -> Option<AudioChunk> {
            self.audio_queue.pop_front()
        }

        /// True once EOF was reached and decoders flushed; queues
        /// may still hold frames to take.
        pub fn is_drained(&self) -> bool {
            self.eof && self.flushed
        }

        /// Read packets until at least one frame/chunk is queued.
        /// Returns false at end of stream (queues drained by caller).
        fn pump(&mut self) -> Result<bool, String> {
            if self.eof {
                if !self.flushed {
                    self.flushed = true;
                    self.flush_decoders()?;
                    return Ok(!self.video_queue.is_empty() || !self.audio_queue.is_empty());
                }
                return Ok(false);
            }
            // PacketIter borrows ictx; collect one packet, then drop
            // the iterator before touching the decoders.
            let packet = {
                let mut iter = self.ictx.packets();
                iter.next()
            };
            let Some(packet) = packet else {
                self.eof = true;
                return self.pump();
            };
            let (stream, packet) = packet.map_err(|e| err("read packet", e))?;
            let index = stream.index();
            if self.video.as_ref().map(|v| v.index) == Some(index) {
                let video = self.video.as_mut().unwrap();
                video
                    .decoder
                    .send_packet(&packet)
                    .map_err(|e| err("send video packet", e))?;
                self.drain_video()?;
            } else if self.audio.as_ref().map(|a| a.index) == Some(index) {
                let audio = self.audio.as_mut().unwrap();
                audio
                    .decoder
                    .send_packet(&packet)
                    .map_err(|e| err("send audio packet", e))?;
                self.drain_audio()?;
            }
            Ok(true)
        }

        fn flush_decoders(&mut self) -> Result<(), String> {
            if let Some(video) = &mut self.video {
                let _ = video.decoder.send_eof();
            }
            self.drain_video()?;
            if let Some(audio) = &mut self.audio {
                let _ = audio.decoder.send_eof();
            }
            self.drain_audio()?;
            // Drain the resampler's internal delay tail.
            if let Some(audio) = &mut self.audio {
                if let Some(resampler) = &mut audio.resampler {
                    loop {
                        let mut out = ff::frame::Audio::new(
                            ff::format::Sample::F32(ff::format::sample::Type::Packed),
                            8192,
                            ff::ChannelLayout::default_for_channels(self.audio_out_channels as u32)
                                .mask()
                                .expect("default layout has a mask"),
                        );
                        match resampler.flush(&mut out) {
                            Ok(_) if out.samples() > 0 => {
                                let chunk = chunk_from_resampled(
                                    &out,
                                    self.audio_out_rate,
                                    self.audio_out_channels,
                                    0.0,
                                );
                                if let Some(chunk) = chunk {
                                    self.audio_queue.push_back(chunk);
                                }
                            }
                            _ => break,
                        }
                    }
                }
            }
            Ok(())
        }

        fn drain_video(&mut self) -> Result<(), String> {
            let Some(video) = &mut self.video else {
                return Ok(());
            };
            let time_base = video.time_base;
            loop {
                let mut frame = ff::frame::Video::empty();
                match video.decoder.receive_frame(&mut frame) {
                    Ok(()) => {
                        let pts = frame
                            .timestamp()
                            .or_else(|| frame.pts())
                            .map(|ts| {
                                ts as f64 * time_base.numerator() as f64
                                    / time_base.denominator().max(1) as f64
                            })
                            .unwrap_or(0.0);
                        if self.want_video {
                            let rgba = scale_to_rgba(video, &frame, pts, self.video_max_box)?;
                            self.video_queue.push_back(rgba);
                        }
                    }
                    Err(ff::Error::Other { errno }) if errno == EAGAIN => break,
                    Err(ff::Error::Eof) => break,
                    Err(e) => return Err(err("receive video frame", e)),
                }
            }
            Ok(())
        }

        fn drain_audio(&mut self) -> Result<(), String> {
            let out_rate = self.audio_out_rate;
            let out_channels = self.audio_out_channels;
            let Some(audio) = &mut self.audio else {
                return Ok(());
            };
            let time_base = audio.time_base;
            loop {
                let mut frame = ff::frame::Audio::empty();
                match audio.decoder.receive_frame(&mut frame) {
                    Ok(()) => {
                        let pts = frame
                            .timestamp()
                            .or_else(|| frame.pts())
                            .map(|ts| {
                                ts as f64 * time_base.numerator() as f64
                                    / time_base.denominator().max(1) as f64
                            })
                            .unwrap_or(0.0);
                        if frame.rate() > 0 {
                            audio.fallback_rate = frame.rate();
                        }
                        if frame.ch_layout().channels() > 0 {
                            audio.fallback_channels =
                                frame.ch_layout().channels().clamp(1, u16::MAX as u32) as u16;
                        }
                        if self.want_audio {
                            let mut frame = frame;
                            if frame.ch_layout().mask().is_none() {
                                // PCM-in-mov frames report UNSPEC
                                // order; swr rejects the mismatch in
                                // resampler.run (AVERROR_INPUT_CHANGED).
                                // Stamp the canonical layout that
                                // resample_chunk configured.
                                frame.set_ch_layout(ff::ChannelLayout::default_for_channels(
                                    frame.ch_layout().channels().max(1),
                                ));
                            }
                            if let Some(chunk) =
                                resample_chunk(audio, &frame, pts, out_rate, out_channels)?
                            {
                                self.audio_queue.push_back(chunk);
                            }
                        }
                    }
                    Err(ff::Error::Other { errno }) if errno == EAGAIN => break,
                    Err(ff::Error::Eof) => break,
                    Err(e) => return Err(err("receive audio frame", e)),
                }
            }
            Ok(())
        }
    }

    fn scale_to_rgba(
        video: &mut VideoStream,
        frame: &ff::frame::Video,
        pts_secs: f64,
        max_box: Option<(u32, u32)>,
    ) -> Result<RgbaFrame, String> {
        let (out_w, out_h) = match max_box {
            Some((box_w, box_h)) => {
                if frame.width() <= box_w && frame.height() <= box_h {
                    (frame.width(), frame.height())
                } else {
                    let rect =
                        crate::compose::fit_rect(frame.width(), frame.height(), box_w, box_h);
                    (rect.width, rect.height)
                }
            }
            None => preview_dimensions(frame.width(), frame.height()),
        };
        let need_new = match &video.scaler {
            Some((w, h, ow, oh, format, _)) => {
                *w != frame.width()
                    || *h != frame.height()
                    || *ow != out_w
                    || *oh != out_h
                    || *format != frame.format()
            }
            None => true,
        };
        if need_new {
            let scaler = ff::software::scaling::Context::get(
                frame.format(),
                frame.width(),
                frame.height(),
                ff::format::Pixel::RGBA,
                out_w,
                out_h,
                ff::software::scaling::Flags::BILINEAR,
            )
            .map_err(|e| err("create scaler", e))?;
            video.scaler = Some((
                frame.width(),
                frame.height(),
                out_w,
                out_h,
                frame.format(),
                scaler,
            ));
        }
        let scaler = &mut video.scaler.as_mut().unwrap().5;
        let mut out = ff::frame::Video::empty();
        scaler
            .run(frame, &mut out)
            .map_err(|e| err("scale frame", e))?;
        // Copy rows honoring stride into a packed buffer.
        let stride = out.stride(0);
        let row_bytes = (out_w * 4) as usize;
        let src = out.data(0);
        let mut data = Vec::with_capacity(row_bytes * out_h as usize);
        for row in 0..out_h as usize {
            let start = row * stride;
            data.extend_from_slice(&src[start..start + row_bytes]);
        }
        Ok(RgbaFrame {
            width: out_w,
            height: out_h,
            data,
            pts_secs,
        })
    }

    fn chunk_from_resampled(
        out: &ff::frame::Audio,
        out_rate: u32,
        out_channels: u16,
        pts_secs: f64,
    ) -> Option<AudioChunk> {
        let samples = out.samples();
        if samples == 0 {
            return None;
        }
        let bytes = out.data(0);
        let count = samples * out_channels as usize;
        let mut interleaved = Vec::with_capacity(count);
        for i in 0..count {
            let offset = i * 4;
            if offset + 4 > bytes.len() {
                break;
            }
            interleaved.push(f32::from_ne_bytes([
                bytes[offset],
                bytes[offset + 1],
                bytes[offset + 2],
                bytes[offset + 3],
            ]));
        }
        Some(AudioChunk {
            sample_rate: out_rate,
            channels: out_channels,
            samples: interleaved,
            pts_secs,
        })
    }

    fn resample_chunk(
        audio: &mut AudioStream,
        frame: &ff::frame::Audio,
        pts_secs: f64,
        out_rate: u32,
        out_channels: u16,
    ) -> Result<Option<AudioChunk>, String> {
        // ch_layout() exists on every supported FFmpeg (5.1-9.x);
        // frame.channels()/channel_layout() were removed in FFmpeg
        // 7.0, so go through the layout for both.
        let src_rate = if frame.rate() > 0 {
            frame.rate()
        } else {
            audio.fallback_rate
        };
        if src_rate == 0 {
            return Ok(None);
        }
        let frame_channels = frame.ch_layout().channels();
        let src_channels = if frame_channels > 0 {
            frame_channels.clamp(1, u16::MAX as u32) as u16
        } else {
            audio.fallback_channels
        };
        let key = (
            frame.format(),
            src_rate,
            src_channels,
            out_rate,
            out_channels,
        );
        if audio.resample_key != Some(key) {
            // PCM streams inside mov (Nikon/DSLR recordings) usually
            // carry no channel-layout mask (order UNSPEC); swr needs
            // a native mask layout, and the binding panics on
            // `mask().unwrap()` when fed one without it. Any layout
            // lacking a mask falls back to the canonical layout for
            // that channel count.
            let src_layout = {
                let candidate = if frame_channels > 0 {
                    frame.ch_layout().clone()
                } else {
                    ff::ChannelLayout::default_for_channels(src_channels as u32)
                };
                if candidate.mask().is_none() {
                    ff::ChannelLayout::default_for_channels(src_channels as u32)
                } else {
                    candidate
                }
            };
            let dst_layout = ff::ChannelLayout::default_for_channels(out_channels as u32);
            let resampler = ff::software::resampling::Context::get2(
                frame.format(),
                src_layout,
                src_rate,
                ff::format::Sample::F32(ff::format::sample::Type::Packed),
                dst_layout,
                out_rate,
            )
            .map_err(|e| err("create resampler", e))?;
            audio.resampler = Some(resampler);
            audio.resample_key = Some(key);
        }
        let resampler = audio.resampler.as_mut().unwrap();
        // Pre-allocate enough output capacity: the binding otherwise
        // sizes the output to the input sample count and swresample
        // truncates when upsampling (44.1k -> 48k lost ~8%).
        let capacity =
            (frame.samples() as u64 * out_rate as u64 / src_rate.max(1) as u64) as usize + 1024;
        let mut out = ff::frame::Audio::new(
            ff::format::Sample::F32(ff::format::sample::Type::Packed),
            capacity,
            ff::ChannelLayout::default_for_channels(out_channels as u32)
                .mask()
                .expect("default layout has a mask"),
        );
        resampler
            .run(frame, &mut out)
            .map_err(|e| err("resample audio", e))?;
        Ok(chunk_from_resampled(&out, out_rate, out_channels, pts_secs))
    }
}

#[cfg(feature = "libav")]
pub use libav::{probe_file_libav, LibavDecoder};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_dimensions_caps_width_keeps_aspect() {
        assert_eq!(preview_dimensions(640, 360), (640, 360));
        assert_eq!(preview_dimensions(1920, 1080), (960, 540));
        assert_eq!(preview_dimensions(3840, 2160), (960, 540));
        assert_eq!(preview_dimensions(0, 0), (0, 0));
        let (w, h) = preview_dimensions(1000, 333);
        assert_eq!(w, 960);
        assert_eq!(h % 2, 0);
    }

    #[test]
    fn audio_chunk_duration() {
        let chunk = AudioChunk {
            sample_rate: 48_000,
            channels: 2,
            samples: vec![0.0; 48_000],
            pts_secs: 0.0,
        };
        assert!((chunk.duration_secs() - 0.5).abs() < 1e-9);
    }

    #[test]
    fn frame_pixel_and_dimension_edges() {
        let frame = RgbaFrame {
            width: 2,
            height: 2,
            data: vec![
                1, 2, 3, 4, 5, 6, 7, 8, //
                9, 10, 11, 12, 13, 14, 15, 16,
            ],
            pts_secs: 1.5,
        };
        assert_eq!(frame.pixel(0, 0), [1, 2, 3, 4]);
        assert_eq!(frame.pixel(1, 0), [5, 6, 7, 8]);
        assert_eq!(frame.pixel(0, 1), [9, 10, 11, 12]);
        assert_eq!(frame.pixel(1, 1), [13, 14, 15, 16]);
        // Preview dims: at cap unchanged, portrait capped
        // by width, tiny height floored to even 2, zero
        // dims pass through.
        assert_eq!(preview_dimensions(960, 540), (960, 540));
        assert_eq!(preview_dimensions(961, 540), (960, 538));
        assert_eq!(preview_dimensions(4000, 10), (960, 2));
        assert_eq!(preview_dimensions(0, 100), (0, 100));
        assert_eq!(preview_dimensions(100, 0), (100, 0));
        // Audio duration degenerate rates.
        for (rate, channels) in [(0, 2), (48_000, 0), (0, 0)] {
            let chunk = AudioChunk {
                sample_rate: rate,
                channels,
                samples: vec![0.0; 100],
                pts_secs: 0.0,
            };
            assert_eq!(chunk.duration_secs(), 0.0);
        }
        let empty = AudioChunk {
            sample_rate: 44_100,
            channels: 1,
            samples: Vec::new(),
            pts_secs: 0.0,
        };
        assert_eq!(empty.duration_secs(), 0.0);
    }
}

#[cfg(all(test, feature = "libav"))]
mod libav_tests {
    use super::*;
    use std::path::PathBuf;
    use std::process::Command;

    fn ffmpeg_available() -> bool {
        Command::new("ffmpeg")
            .arg("-version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    fn temp_media(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "strandcut-libav-{tag}-{}-{}.mp4",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    /// Red 1s then blue 1s, 320x240@30, plus 440Hz sine audio.
    fn make_two_color_media() -> Option<PathBuf> {
        if !ffmpeg_available() {
            return None;
        }
        let path = temp_media("twocolor");
        let status = Command::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=red:size=320x240:rate=30:duration=1",
                "-f",
                "lavfi",
                "-i",
                "color=c=blue:size=320x240:rate=30:duration=1",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=2",
                "-filter_complex",
                "[0:v][1:v]concat=n=2:v=1:a=0[v]",
                "-map",
                "[v]",
                "-map",
                "2:a",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-shortest",
            ])
            .arg(&path)
            .status()
            .ok()?;
        status.success().then_some(path)
    }

    /// Nikon/DSLR-style mov: H.264 video + **uncompressed PCM audio**
    /// (`pcm_s16le`). Such streams carry no channel-layout mask
    /// (order UNSPEC) and previously panicked the decoder inside the
    /// ffmpeg binding (`mask().unwrap()` in swr context creation) —
    /// the user-visible symptom was a black, silent monitor.
    fn make_pcm_audio_mov() -> Option<PathBuf> {
        if !ffmpeg_available() {
            return None;
        }
        let path = temp_media("pcm-mov").with_extension("mov");
        let status = Command::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x240:rate=30:duration=1",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=1",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "pcm_s16le",
                "-ar",
                "48000",
                "-shortest",
            ])
            .arg(&path)
            .status()
            .ok()?;
        status.success().then_some(path)
    }

    #[test]
    fn libav_decodes_mov_with_unmasked_pcm_audio() {
        let Some(path) = make_pcm_audio_mov() else {
            return;
        };
        let mut decoder = LibavDecoder::open(&path).expect("open pcm-audio mov");
        assert!(decoder.has_video() && decoder.has_audio());
        // Video frames decode (this alone panicked before the fix).
        let frame = decoder.frame_at(0.0).expect("decode frame");
        assert!(frame.is_some(), "expected a frame at t=0");
        // Audio chunks decode without panicking and carry samples.
        decoder.set_audio_output(48_000, 2);
        let mut saw_audio = false;
        for _ in 0..64 {
            match decoder.next_audio_chunk() {
                Ok(Some(chunk)) if !chunk.samples.is_empty() => {
                    saw_audio = true;
                    break;
                }
                Ok(_) => {}
                Err(e) => panic!("audio decode failed: {e}"),
            }
        }
        assert!(saw_audio, "expected at least one non-empty audio chunk");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn libav_probe_matches_ffprobe() {
        let Some(path) = make_two_color_media() else {
            return;
        };
        let libav = probe_file_libav(&path).unwrap();
        let ffprobe = crate::probe_file_ffprobe(&path).unwrap();
        assert_eq!(libav.kind, ffprobe.kind);
        assert_eq!(libav.width, Some(320));
        assert_eq!(libav.height, Some(240));
        assert_eq!(libav.has_audio, ffprobe.has_audio);
        assert!(libav.has_video && libav.has_audio);
        let d = libav.duration_secs.unwrap();
        assert!((d - 2.0).abs() < 0.2, "duration {d}");
        assert!((libav.fps.unwrap() - 30.0).abs() < 0.1);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn libav_frame_at_is_frame_exact_across_color_cut() {
        let Some(path) = make_two_color_media() else {
            return;
        };
        let mut decoder = LibavDecoder::open(&path).unwrap();
        assert!(decoder.has_video() && decoder.has_audio());

        let red = decoder.frame_at(0.5).unwrap().expect("red frame");
        assert_eq!((red.width, red.height), (320, 240));
        assert_eq!(red.data.len(), 320 * 240 * 4);
        let [r, g, b, _] = red.pixel(160, 120);
        assert!(r > 180 && g < 80 && b < 80, "expected red, got {r},{g},{b}");
        assert!(
            red.pts_secs >= 0.5 && red.pts_secs < 0.6,
            "pts {}",
            red.pts_secs
        );

        let blue = decoder.frame_at(1.5).unwrap().expect("blue frame");
        let [r, g, b, _] = blue.pixel(160, 120);
        assert!(
            b > 180 && r < 80 && g < 80,
            "expected blue, got {r},{g},{b}"
        );
        assert!(blue.pts_secs >= 1.5 && blue.pts_secs < 1.6);

        // Sequential decode after seek keeps presentation order.
        decoder.seek_to(0.0).unwrap();
        let mut last_pts = -1.0;
        let mut count = 0;
        while let Some(frame) = decoder.next_video_frame().unwrap() {
            assert!(frame.pts_secs >= last_pts);
            last_pts = frame.pts_secs;
            count += 1;
        }
        assert!(count >= 55, "decoded {count} frames of 60");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn libav_vp9_alpha_webm_decodes_with_alpha() {
        // Background-removal output is VP9 yuva420p WebM; the
        // native VP9 decoder drops alpha, libvpx-vp9 keeps it.
        let path =
            std::env::temp_dir().join(format!("strandcut-vp9alpha-{}.webm", std::process::id()));
        let status = std::process::Command::new("ffmpeg")
            .args([
                "-v", "error", "-y",
                "-f", "lavfi",
                "-i", "color=c=blue:s=64x64:r=5:d=1,format=rgba,geq=r='r(X,Y)':g='g(X,Y)':b='b(X,Y)':a='if(between(X,16,47)*between(Y,16,47),255,0)'",
                "-c:v", "libvpx-vp9", "-pix_fmt", "yuva420p",
                "-auto-alt-ref", "0", "-b:v", "0", "-crf", "10",
            ])
            .arg(&path)
            .status();
        match status {
            Ok(s) if s.success() => {}
            _ => return, // ffmpeg/libvpx unavailable: skip
        }
        let mut decoder = LibavDecoder::open(&path).unwrap();
        let frame = decoder.frame_at(0.0).unwrap().expect("frame");
        let px = |x: usize, y: usize| {
            let i = (y * frame.width as usize + x) * 4;
            frame.data[i + 3]
        };
        assert!(px(2, 2) < 16, "corner alpha {}", px(2, 2));
        assert!(px(32, 32) > 240, "center alpha {}", px(32, 32));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn libav_audio_decode_resamples_sine() {
        let Some(path) = make_two_color_media() else {
            return;
        };
        let mut decoder = LibavDecoder::open(&path).unwrap();
        decoder.set_audio_output(48_000, 2);
        let mut total_frames = 0usize;
        let mut sum_sq = 0.0f64;
        let mut crossings = 0usize;
        let mut prev = 0.0f32;
        while let Some(chunk) = decoder.next_audio_chunk().unwrap() {
            assert_eq!(chunk.sample_rate, 48_000);
            assert_eq!(chunk.channels, 2);
            total_frames += chunk.samples.len() / 2;
            for frame in chunk.samples.as_chunks::<2>().0.iter() {
                let s = frame[0];
                sum_sq += (s as f64) * (s as f64);
                if (prev <= 0.0 && s > 0.0) || (prev >= 0.0 && s < 0.0) {
                    crossings += 1;
                }
                prev = s;
            }
        }
        // ~2s at 48kHz.
        assert!(
            (total_frames as f64 - 96_000.0).abs() < 4_800.0,
            "frames {total_frames}"
        );
        let rms = (sum_sq / total_frames as f64).sqrt();
        assert!(rms > 0.05, "rms {rms}");
        // 440Hz sine: ~880 zero crossings/sec over ~2s.
        let freq = crossings as f64 / 2.0 / (total_frames as f64 / 48_000.0);
        assert!((freq - 440.0).abs() < 25.0, "freq {freq}");
        let _ = std::fs::remove_file(&path);
    }
}
