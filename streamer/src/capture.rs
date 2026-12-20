//! Read the Xvfb root image and convert to planar YUV.
// Modified from ndk-vnrit 0.1.29 (Apache-2.0).

use crate::input::InputState;
use anyhow::{Context, Result};
use std::os::fd::{AsRawFd, IntoRawFd};
use std::os::unix::net::UnixStream;
use std::sync::{
    Arc,
    atomic::{AtomicI32, AtomicU64},
};
use vnrit_libyuv::{ArgbImage, I420ImageMut, ImageSize};
use x11rb::connection::Connection;
use x11rb::protocol::shm::{self, Seg};
use x11rb::protocol::xinput::{self, EventMask, XIEventMask};
use x11rb::protocol::xproto::{self, Window};
use x11rb::protocol::xtest;
use x11rb::rust_connection::{DefaultStream, RustConnection};
use x11rb_protocol::xauth::get_auth;
pub(crate) struct CaptureState {
    conn: RustConnection,
    root: Window,
}
struct ShmScreenCapture {
    conn: Arc<CaptureState>,
    width: u16,
    height: u16,
    shmseg: Seg,
    // SAFETY: shm_ptr is a valid mmap'd region of shm_size bytes, owned by this struct.
    // It is only accessed from the single spawn_blocking capture task via capture().
    // Drop calls munmap which is safe as long as no concurrent access exists —
    // guaranteed because capture() and Drop run sequentially in the same task.
    shm_ptr: *mut u8,
    shm_size: usize,
}
unsafe impl Send for ShmScreenCapture {}

impl ShmScreenCapture {
    fn try_new(
        capture: Arc<CaptureState>,
        width: u16,
        height: u16,
        depth: u8,
    ) -> Result<Option<Self>> {
        let shm_size = usize::from(width) * usize::from(height) * 4;
        // Query MIT-SHM version to verify availability
        let ver = match shm::query_version(&capture.conn) {
            Ok(cookie) => match cookie.reply() {
                Ok(reply) => reply,
                Err(e) => {
                    log::debug!(
                        "[shm] MIT-SHM reply error: {:?}, falling back to get_image",
                        e
                    );
                    return Ok(None);
                }
            },
            Err(e) => {
                log::debug!(
                    "[shm] MIT-SHM query failed: {}, falling back to get_image",
                    e
                );
                return Ok(None);
            }
        };

        if ver.major_version == 0 && ver.minor_version == 0 {
            log::debug!("[shm] MIT-SHM extension missing, falling back to get_image");
            return Ok(None);
        }

        log::debug!(
            "[shm] MIT-SHM v{}.{}, allocating {} bytes ({}x{}x{})",
            ver.major_version,
            ver.minor_version,
            shm_size,
            width,
            height,
            depth
        );

        let shmseg = capture
            .conn
            .generate_id()
            .context("failed to generate SHM seg ID")?;

        // Ask the X server to allocate shared memory and return a file descriptor
        let cookie = shm::create_segment(&capture.conn, shmseg, shm_size as u32, false)
            .context("SHM create_segment failed")?;
        let reply = cookie.reply().context("SHM create_segment reply failed")?;

        let raw_fd = reply.shm_fd.into_raw_fd();

        // Map the FD into our address space
        let shm_ptr = unsafe {
            let ptr = libc::mmap(
                std::ptr::null_mut(),
                shm_size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                raw_fd,
                0,
            );
            if ptr == libc::MAP_FAILED {
                libc::close(raw_fd);
                return Err(anyhow::anyhow!(
                    "mmap failed for SHM segment: size={}",
                    shm_size
                ));
            }
            ptr as *mut u8
        };

        // Close fd — mmap keeps a reference to the underlying file
        unsafe {
            libc::close(raw_fd);
        }

        log::debug!(
            "[shm] segment allocated at {:?} ({} bytes)",
            shm_ptr,
            shm_size
        );

        Ok(Some(Self {
            conn: capture,
            width,
            height,
            shmseg,
            shm_ptr,
            shm_size,
        }))
    }
    fn capture_to_i420(&mut self, output: &mut [u8]) -> Result<()> {
        let cookie = shm::get_image(
            &self.conn.conn,
            self.conn.root, // drawable
            0,              // x offset
            0,              // y offset
            self.width,
            self.height,
            !0, // plane_mask = all planes
            2,  // format = ZPixmap
            self.shmseg,
            0, // offset in shared memory
        )
        .context("SHM get_image failed")?;
        let _reply = cookie.reply().context("SHM get_image reply failed")?;

        // Read BGRA directly from shared memory and convert to I420 in one step.
        // SAFETY: shm_ptr points to X server's shared memory, written by get_image.
        let bgra_slice = unsafe { std::slice::from_raw_parts(self.shm_ptr, self.shm_size) };

        convert(bgra_slice, self.width, self.height, output)
    }
}
impl Drop for ShmScreenCapture {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.shm_ptr as *mut libc::c_void, self.shm_size);
        }
        let _ = shm::detach(&self.conn.conn, self.shmseg);
        log::debug!("[shm] cleaned up segment {:?}", self.shm_ptr);
    }
}

pub(crate) struct ScreenCapture {
    conn: Arc<CaptureState>,
    shared: Option<ShmScreenCapture>,
    width: u16,
    height: u16,
}
impl ScreenCapture {
    pub(crate) fn new(conn: Arc<CaptureState>, width: u16, height: u16, depth: u8) -> Self {
        let shared =
            ShmScreenCapture::try_new(conn.clone(), width, height, depth).unwrap_or_else(|err| {
                log::warn!("MIT-SHM unavailable: {err}");
                None
            });
        log::info!(
            "X11 capture via {}",
            if shared.is_some() {
                "MIT-SHM"
            } else {
                "get_image"
            }
        );
        Self {
            conn,
            shared,
            width,
            height,
        }
    }
    pub(crate) fn capture_to_i420(&mut self, output: &mut [u8]) -> Result<()> {
        if let Some(shared) = self.shared.as_mut() {
            return shared.capture_to_i420(output);
        }
        let image = xproto::get_image(
            &self.conn.conn,
            xproto::ImageFormat::Z_PIXMAP,
            self.conn.root,
            0,
            0,
            self.width,
            self.height,
            !0,
        )?
        .reply()?;
        convert(&image.data, self.width, self.height, output)
    }
}

// X11's 32-bit little-endian ZPixmap is called ARGB by libyuv.
fn convert(bgra: &[u8], width: u16, height: u16, buf: &mut [u8]) -> Result<()> {
    let width = usize::from(width);
    let height = usize::from(height);
    let y_size = width * height;
    let uv_size = y_size / 4;
    let src = ArgbImage {
        data: bgra,
        stride: width * 4,
    };
    let (y_plane, rest) = buf.split_at_mut(y_size);
    let (u_plane, v_plane) = rest.split_at_mut(uv_size);
    let mut dst = I420ImageMut {
        y: y_plane,
        y_stride: width,
        u: u_plane,
        u_stride: width / 2,
        v: v_plane,
        v_stride: width / 2,
    };
    let size = ImageSize::new(width, height);

    vnrit_libyuv::argb_to_i420(&src, &mut dst, size).context("ARGBToI420")
}
/// Connect to an X11 display, trying standard method first then Termux socket.
pub(crate) fn connect_to_display(display: &str) -> Result<(RustConnection, usize)> {
    // Always construct the connection manually so we can set SO_RCVTIMEO
    // on the socket.  The X server is always on a local Unix socket or
    // Termux path — there is no remote display scenario.
    let display_num: u16 = display
        .trim_start_matches(':')
        .split('.')
        .next()
        .and_then(|s| s.parse().ok())
        .context("invalid display format")?;

    // Try the standard X11 socket path first, then fall back to Termux.
    let sock = format!("/tmp/.X11-unix/X{}", display_num);
    let unix_stream = match UnixStream::connect(&sock) {
        Ok(s) => s,
        Err(_) => {
            let termux_sock = format!(
                "/data/data/com.termux/files/usr/tmp/.X11-unix/X{}",
                display_num
            );
            log::info!("[x11] connecting via Termux socket path: {}", termux_sock);
            UnixStream::connect(&termux_sock).context("cannot connect to Termux X11 socket")?
        }
    };

    // Set 5-second receive timeout on all X11 sockets so that blocking
    // reply() calls (e.g. mit-shm get_image) don't hang forever.
    let fd = unix_stream.as_raw_fd();
    let tv = libc::timeval {
        tv_sec: 5,
        tv_usec: 0,
    };
    unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_RCVTIMEO,
            &tv as *const _ as *const libc::c_void,
            std::mem::size_of::<libc::timeval>() as libc::socklen_t,
        );
    }
    log::info!("[x11] SO_RCVTIMEO=5s set on display {}", display);

    let (stream, (family, address)) =
        DefaultStream::from_unix_stream(unix_stream).context("from_unix_stream failed")?;
    let (auth_name, auth_data) = get_auth(family, &address, display_num)
        .unwrap_or(None)
        .unwrap_or_else(|| (Vec::new(), Vec::new()));
    let conn = RustConnection::connect_to_stream_with_auth_info(stream, 0, auth_name, auth_data)
        .context("connect_to_stream failed")?;
    log::info!("[x11] connected");
    Ok((conn, 0usize))
}

pub(crate) fn setup_x11_connections(
    display: &str,
    keycode_cache: std::sync::Arc<std::collections::HashMap<u32, u8>>,
) -> Result<(
    Arc<CaptureState>,
    Arc<InputState>,
    u16,
    u16,
    u8,
    RustConnection,
)> {
    log::info!(
        "[x11] connecting to display {} (capture connection)",
        display
    );

    let (cap_conn, screen_num) = connect_to_display(display)?;
    let screen = &cap_conn.setup().roots[screen_num];
    let root = screen.root;
    let screen_width = screen.width_in_pixels;
    let screen_height = screen.height_in_pixels;
    let screen_depth = screen.root_depth;
    anyhow::ensure!(
        screen_depth == 24
            && cap_conn
                .setup()
                .pixmap_formats
                .iter()
                .any(|fmt| fmt.depth == 24 && fmt.bits_per_pixel == 32),
        "Xvfb needs a 24-bit screen padded to 32 bits"
    );
    anyhow::ensure!(
        screen_width % 2 == 0 && screen_height % 2 == 0,
        "H.264 needs even dimensions"
    );

    // Second connection for input injection (keyboard/mouse)
    log::info!("[x11] connecting to display {} (input connection)", display);
    let (inp_conn, _) = connect_to_display(display)?;

    // Verify XTest extension on input connection
    let xtest_cookie = xtest::get_version(&inp_conn, 2, 2).context("XTest not available")?;
    xtest_cookie.reply().context("XTest query failed")?;

    // Get current pointer position on input connection
    let ptr = xproto::query_pointer(&inp_conn, root)
        .context("query_pointer failed")?
        .reply()
        .context("query_pointer reply failed")?;

    let setup = inp_conn.setup();

    log::info!(
        "[x11] connected, root=0x{:x}, pointer=({},{}), dims={}x{}, keycodes={}-{}",
        root,
        ptr.root_x,
        ptr.root_y,
        screen_width,
        screen_height,
        setup.min_keycode,
        setup.max_keycode
    );

    // Third connection for event-driven cursor tracking via XI2
    log::info!(
        "[x11] connecting to display {} (xi2 event connection)",
        display
    );
    let (evt_conn, _) = connect_to_display(display)?;

    // Query XI2 version
    let xi_ver = xinput::xi_query_version(&evt_conn, 2, 0)
        .context("XI2 query_version failed")?
        .reply()
        .context("XI2 query_version reply failed")?;
    log::info!(
        "[x11] XI2 version: {}.{}",
        xi_ver.major_version,
        xi_ver.minor_version
    );

    // Select XI_Motion events on root window for all master devices
    xinput::xi_select_events(
        &evt_conn,
        root,
        &[EventMask {
            deviceid: 1, // XIAllMasterDevices
            mask: vec![XIEventMask::MOTION],
        }],
    )
    .context("XI2 select_events failed")?;
    evt_conn.flush()?;

    let capture_state = Arc::new(CaptureState {
        conn: cap_conn,
        root,
    });

    let input_state = Arc::new(InputState {
        conn: inp_conn,
        root,
        screen_w: screen_width,
        screen_h: screen_height,
        cursor_x: AtomicI32::new(ptr.root_x as i32),
        cursor_y: AtomicI32::new(ptr.root_y as i32),
        last_sent_packed: AtomicU64::new(u64::MAX),
        keycode_cache,
        pressed_keys: Default::default(),
        pressed_buttons: Default::default(),
    });

    Ok((
        capture_state,
        input_state,
        screen_width,
        screen_height,
        screen_depth,
        evt_conn,
    ))
}
