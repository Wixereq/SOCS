use crate::media::{BufferRef, check};
use anyhow::{Context, Result, ensure};
use ffmpeg_next::{ffi, filter, format::Pixel, frame};
use std::{
    ffi::c_void,
    os::fd::{AsRawFd, BorrowedFd, OwnedFd},
    sync::{Arc, mpsc::Sender},
};

pub(crate) const LINEAR: u64 = 0;
pub(crate) const IMPLICIT: u64 = (1 << 56) - 1;

pub(crate) struct Release {
    pub address: usize,
    pub generation: u64,
    pub released: Sender<(usize, u64)>,
}

impl Drop for Release {
    fn drop(&mut self) {
        let _ = self.released.send((self.address, self.generation));
    }
}

pub(crate) struct Plane {
    pub fd: OwnedFd,
    pub size: usize,
    pub offset: usize,
    pub stride: usize,
    pub modifier: u64,
    pub pixel: Pixel,
    _release: Release,
}

impl Plane {
    /// The PipeWire data must come from the buffer held by `release`.
    pub unsafe fn from_pipewire(
        data: &pipewire::spa::sys::spa_data,
        pixel: Pixel,
        modifier: u64,
        release: Release,
        width: u32,
        height: u32,
    ) -> Result<Option<Self>> {
        ensure!(
            matches!(modifier, LINEAR | IMPLICIT),
            "Unsupported DMA-BUF modifier"
        );
        ensure!(
            data.fd >= 0 && !data.chunk.is_null(),
            "PipeWire supplied an invalid DMA-BUF"
        );
        // PipeWire owns both the descriptor and chunk while the dequeued buffer is leased.
        let chunk = unsafe { &*data.chunk };
        if chunk.size == 0 {
            return Ok(None);
        }
        let stride = usize::try_from(chunk.stride).context("Negative DMA-BUF stride")?;
        let row = width as usize * 4;
        ensure!(stride >= row, "DMA-BUF stride is smaller than the picture");
        let offset = data.mapoffset as usize + chunk.offset as usize;
        let needed = (height as usize - 1)
            .checked_mul(stride)
            .and_then(|bytes| bytes.checked_add(row))
            .context("DMA-BUF size overflow")?;
        let fd = unsafe { BorrowedFd::borrow_raw(i32::try_from(data.fd)?) }.try_clone_to_owned()?;
        // DMA-BUF supports SEEK_END to query the size of the underlying object.
        let reported = unsafe { libc::lseek(fd.as_raw_fd(), 0, libc::SEEK_END) };
        if reported >= 0 {
            unsafe { libc::lseek(fd.as_raw_fd(), 0, libc::SEEK_SET) };
        }
        let size =
            usize::try_from(reported).unwrap_or(data.mapoffset as usize + data.maxsize as usize);
        ensure!(
            offset <= size && needed <= size - offset,
            "DMA-BUF does not contain the full picture"
        );
        Ok(Some(Self {
            fd,
            size,
            offset,
            stride,
            modifier,
            pixel,
            _release: release,
        }))
    }

    fn descriptor(&self) -> Result<ffi::AVDRMFrameDescriptor> {
        let fourcc = match self.pixel {
            Pixel::BGRZ => *b"XR24",
            Pixel::BGRA => *b"AR24",
            _ => anyhow::bail!("Unsupported DMA-BUF pixel format"),
        };
        // The unused entries in the descriptor are initialized to their required zero values.
        let mut descriptor: ffi::AVDRMFrameDescriptor = unsafe { std::mem::zeroed() };
        descriptor.nb_objects = 1;
        descriptor.objects[0] = ffi::AVDRMObjectDescriptor {
            fd: self.fd.as_raw_fd(),
            size: self.size,
            format_modifier: self.modifier,
        };
        descriptor.nb_layers = 1;
        descriptor.layers[0].format = u32::from_le_bytes(fourcc);
        descriptor.layers[0].nb_planes = 1;
        descriptor.layers[0].planes[0] = ffi::AVDRMPlaneDescriptor {
            object_index: 0,
            offset: self.offset.try_into()?,
            pitch: self.stride.try_into()?,
        };
        Ok(descriptor)
    }
}

struct ImportedPlane {
    descriptor: ffi::AVDRMFrameDescriptor,
    _lease: Arc<Plane>,
}

unsafe extern "C" fn free_plane(opaque: *mut c_void, _: *mut u8) {
    // This is the box passed to av_buffer_create below, reclaimed once by FFmpeg.
    drop(unsafe { Box::from_raw(opaque.cast::<ImportedPlane>()) });
}

fn drm_frame(plane: &Arc<Plane>, width: u32, height: u32, pts: i64) -> Result<frame::Video> {
    let descriptor = plane.descriptor()?;
    let owner = Box::into_raw(Box::new(ImportedPlane {
        descriptor,
        _lease: plane.clone(),
    }));
    let mut frame = frame::Video::empty();
    unsafe {
        let data = (&raw mut (*owner).descriptor).cast::<u8>();
        let buffer = ffi::av_buffer_create(
            data,
            std::mem::size_of::<ffi::AVDRMFrameDescriptor>(),
            Some(free_plane),
            owner.cast(),
            0,
        );
        if buffer.is_null() {
            drop(Box::from_raw(owner));
            anyhow::bail!("Cannot allocate a reference for the DMA-BUF");
        }
        let raw = &mut *frame.as_mut_ptr();
        raw.format = ffi::AVPixelFormat::AV_PIX_FMT_DRM_PRIME as i32;
        raw.width = width as i32;
        raw.height = height as i32;
        raw.buf[0] = buffer;
        raw.data[0] = data;
    }
    frame.set_pts(Some(pts));
    Ok(frame)
}

type SyncSurface = unsafe extern "C" fn(*mut c_void, u32) -> i32;

struct VaSync {
    library: *mut c_void,
    sync_surface: SyncSurface,
}

impl VaSync {
    fn load() -> Result<Self> {
        unsafe {
            let library = libc::dlopen(c"libva.so.2".as_ptr(), libc::RTLD_LOCAL | libc::RTLD_NOW);
            ensure!(
                !library.is_null(),
                "Cannot load libva for DMA-BUF synchronization"
            );
            let sync_surface = libc::dlsym(library, c"vaSyncSurface".as_ptr());
            if sync_surface.is_null() {
                libc::dlclose(library);
                anyhow::bail!("libva does not export vaSyncSurface");
            }
            Ok(Self {
                library,
                sync_surface: std::mem::transmute::<*mut c_void, SyncSurface>(sync_surface),
            })
        }
    }
}

impl Drop for VaSync {
    fn drop(&mut self) {
        unsafe { libc::dlclose(self.library) };
    }
}

pub(crate) struct VaapiScaler {
    graph: filter::Graph,
    import_frames: BufferRef,
    sync: VaSync,
}

impl VaapiScaler {
    pub fn new(
        import_frames: BufferRef,
        width: u32,
        height: u32,
        output_width: u32,
        output_height: u32,
        fps: u32,
    ) -> Result<Self> {
        let mut graph = filter::Graph::new();
        let mut source = graph.add(
            &filter::find("buffer").context("FFmpeg buffer filter is unavailable")?,
            "in",
            &format!(
                "video_size={width}x{height}:pix_fmt=vaapi:time_base=1/{fps}:pixel_aspect=1/1"
            ),
        )?;
        let mut scale = graph.add(
            &filter::find("scale_vaapi").context("FFmpeg scale_vaapi is unavailable")?,
            "scale",
            &format!("w={output_width}:h={output_height}:format=nv12"),
        )?;
        let mut sink = graph.add(
            &filter::find("buffersink").context("FFmpeg buffersink is unavailable")?,
            "out",
            "",
        )?;
        unsafe {
            let parameters = ffi::av_buffersrc_parameters_alloc();
            ensure!(
                !parameters.is_null(),
                "Cannot allocate parameters for the VA-API filter"
            );
            // buffersrc takes its own reference to the frame context.
            (*parameters).hw_frames_ctx = import_frames.0;
            let result = ffi::av_buffersrc_parameters_set(source.as_mut_ptr(), parameters);
            ffi::av_free(parameters.cast());
            check(result)?;
            check(ffi::avfilter_link(
                source.as_mut_ptr(),
                0,
                scale.as_mut_ptr(),
                0,
            ))?;
            check(ffi::avfilter_link(
                scale.as_mut_ptr(),
                0,
                sink.as_mut_ptr(),
                0,
            ))?;
        }
        graph.validate()?;
        Ok(Self {
            graph,
            import_frames,
            sync: VaSync::load()?,
        })
    }

    pub fn output_pool(&mut self) -> Result<BufferRef> {
        let mut sink = self
            .graph
            .get("out")
            .context("Missing VA-API filter sink")?;
        // The sink's borrowed pool stays alive for the lifetime of the graph.
        let reference = unsafe {
            let pool = ffi::av_buffersink_get_hw_frames_ctx(sink.as_mut_ptr());
            ensure!(
                !pool.is_null(),
                "VA-API scaling did not configure a hardware frame pool"
            );
            ffi::av_buffer_ref(pool)
        };
        ensure!(!reference.is_null(), "Cannot retain the VA-API frame pool");
        Ok(BufferRef(reference))
    }

    pub fn convert(
        &mut self,
        plane: &Arc<Plane>,
        width: u32,
        height: u32,
        pts: i64,
    ) -> Result<frame::Video> {
        let source = drm_frame(plane, width, height, pts)?;
        let mut mapped = frame::Video::empty();
        unsafe {
            let destination = &mut *mapped.as_mut_ptr();
            destination.format = ffi::AVPixelFormat::AV_PIX_FMT_VAAPI as i32;
            destination.hw_frames_ctx = ffi::av_buffer_ref(self.import_frames.0);
            ensure!(
                !destination.hw_frames_ctx.is_null(),
                "Cannot retain the VA-API import context"
            );
            check(ffi::av_hwframe_map(
                mapped.as_mut_ptr(),
                source.as_ptr(),
                ffi::AV_HWFRAME_MAP_READ as i32 | ffi::AV_HWFRAME_MAP_DIRECT as i32,
            ))
            .context("VA-API could not import the PipeWire DMA-BUF directly")?;
        }
        mapped.set_pts(Some(pts));
        self.graph
            .get("in")
            .context("Missing VA-API filter source")?
            .source()
            .add(&mapped)?;
        let mut converted = frame::Video::empty();
        self.graph
            .get("out")
            .context("Missing VA-API filter sink")?
            .sink()
            .frame(&mut converted)?;

        // The compositor can reuse its DMA-BUF as soon as the lease is dropped.
        // Wait for video processing here, outside the PipeWire loop.
        unsafe {
            let frames = &*((*self.import_frames.0)
                .data
                .cast::<ffi::AVHWFramesContext>());
            let device = &*(frames.device_ctx);
            let va = &*(device.hwctx.cast::<ffi::AVVAAPIDeviceContext>());
            let surface = (*converted.as_ptr()).data[3] as usize as u32;
            ensure!(
                (self.sync.sync_surface)(va.display, surface) == 0,
                "VA-API could not synchronize the converted frame"
            );
        }
        Ok(converted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ffmpeg_frame_releases_pipewire_buffer_after_last_reference() -> Result<()> {
        let (sender, receiver) = std::sync::mpsc::channel();
        let plane = Arc::new(Plane {
            fd: tempfile::tempfile()?.into(),
            size: 128 * 128 * 4,
            offset: 0,
            stride: 128 * 4,
            modifier: LINEAR,
            pixel: Pixel::BGRZ,
            _release: Release {
                address: 17,
                generation: 1,
                released: sender,
            },
        });
        let frame = drm_frame(&plane, 128, 128, 0)?;
        let mut retained = frame::Video::empty();
        check(unsafe { ffi::av_frame_ref(retained.as_mut_ptr(), frame.as_ptr()) })?;
        let descriptor =
            unsafe { &*((*retained.as_ptr()).data[0].cast::<ffi::AVDRMFrameDescriptor>()) };
        assert_eq!(descriptor.layers[0].format, u32::from_le_bytes(*b"XR24"));
        drop(plane);
        drop(frame);
        assert!(receiver.try_recv().is_err());
        drop(retained);
        assert_eq!(receiver.try_recv()?, (17, 1));
        Ok(())
    }
}
