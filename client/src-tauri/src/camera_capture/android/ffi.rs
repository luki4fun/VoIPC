//! The NDK's camera and image reader (`libcamera2ndk.so`, `libmediandk.so`, API 24), as far as
//! our capture calls them.

#![allow(non_camel_case_types)]

use std::os::raw::{c_char, c_int, c_void};

pub type camera_status_t = c_int;
pub const ACAMERA_OK: camera_status_t = 0;
pub const ACAMERA_ERROR_CAMERA_IN_USE: camera_status_t = -10_010;
pub const ACAMERA_ERROR_MAX_CAMERA_IN_USE: camera_status_t = -10_011;
pub const ACAMERA_ERROR_CAMERA_DISABLED: camera_status_t = -10_012;
pub const ACAMERA_ERROR_PERMISSION_DENIED: camera_status_t = -10_013;

/// `ACameraDevice_ErrorStateCallback`'s codes.
pub const ERROR_CAMERA_IN_USE: c_int = 1;
pub const ERROR_MAX_CAMERAS_IN_USE: c_int = 2;

pub const TEMPLATE_PREVIEW: c_int = 1;
pub const AIMAGE_FORMAT_YUV_420_888: i32 = 0x23;

/// Metadata tags: the section's place in the header's list, shifted, and the tag in it.
pub const ACAMERA_LENS_FACING: u32 = (8 << 16) + 5;
pub const ACAMERA_REQUEST_AVAILABLE_CAPABILITIES: u32 = (12 << 16) + 12;
pub const ACAMERA_SCALER_AVAILABLE_STREAM_CONFIGURATIONS: u32 = (13 << 16) + 10;
pub const ACAMERA_CONTROL_AE_TARGET_FPS_RANGE: u32 = (1 << 16) + 5;
pub const ACAMERA_SENSOR_ORIENTATION: u32 = (14 << 16) + 14;
pub const ACAMERA_LENS_FACING_FRONT: u8 = 0;
pub const ACAMERA_LENS_FACING_BACK: u8 = 1;
pub const ACAMERA_REQUEST_AVAILABLE_CAPABILITIES_BACKWARD_COMPATIBLE: u8 = 0;
/// A metadata entry's type.
pub const ACAMERA_TYPE_BYTE: u8 = 0;
pub const ACAMERA_TYPE_INT32: u8 = 1;

macro_rules! opaque {
    ($($name:ident)*) => {$(
        #[repr(C)]
        pub struct $name {
            _private: [u8; 0],
        }
    )*};
}
opaque! {
    ACameraManager ACameraMetadata ACameraDevice ACameraCaptureSession ACaptureRequest
    ACameraOutputTarget ACaptureSessionOutput ACaptureSessionOutputContainer ANativeWindow
    AImageReader AImage
}

#[repr(C)]
pub struct ACameraIdList {
    pub num_cameras: c_int,
    pub camera_ids: *const *const c_char,
}

#[repr(C)]
pub struct ACameraMetadata_const_entry {
    pub tag: u32,
    pub kind: u8,
    pub count: u32,
    /// A union of typed pointers in the header.
    pub data: *const c_void,
}

#[repr(C)]
pub struct ACameraDevice_StateCallbacks {
    pub context: *mut c_void,
    pub on_disconnected: unsafe extern "C" fn(*mut c_void, *mut ACameraDevice),
    pub on_error: unsafe extern "C" fn(*mut c_void, *mut ACameraDevice, c_int),
}

pub type SessionCallback = unsafe extern "C" fn(*mut c_void, *mut ACameraCaptureSession);

#[repr(C)]
pub struct ACameraCaptureSession_stateCallbacks {
    pub context: *mut c_void,
    pub on_closed: SessionCallback,
    pub on_ready: SessionCallback,
    pub on_active: SessionCallback,
}

#[repr(C)]
pub struct AImageReader_ImageListener {
    pub context: *mut c_void,
    pub on_image_available: Option<unsafe extern "C" fn(*mut c_void, *mut AImageReader)>,
}

#[link(name = "camera2ndk")]
extern "C" {
    pub fn ACameraManager_create() -> *mut ACameraManager;
    pub fn ACameraManager_delete(manager: *mut ACameraManager);
    pub fn ACameraManager_getCameraIdList(
        manager: *mut ACameraManager,
        list: *mut *mut ACameraIdList,
    ) -> camera_status_t;
    pub fn ACameraManager_deleteCameraIdList(list: *mut ACameraIdList);
    pub fn ACameraManager_getCameraCharacteristics(
        manager: *mut ACameraManager,
        id: *const c_char,
        out: *mut *mut ACameraMetadata,
    ) -> camera_status_t;
    pub fn ACameraManager_openCamera(
        manager: *mut ACameraManager,
        id: *const c_char,
        callbacks: *mut ACameraDevice_StateCallbacks,
        out: *mut *mut ACameraDevice,
    ) -> camera_status_t;

    pub fn ACameraMetadata_getConstEntry(
        metadata: *const ACameraMetadata,
        tag: u32,
        out: *mut ACameraMetadata_const_entry,
    ) -> camera_status_t;
    pub fn ACameraMetadata_free(metadata: *mut ACameraMetadata);

    pub fn ACameraDevice_close(device: *mut ACameraDevice) -> camera_status_t;
    pub fn ACameraDevice_createCaptureRequest(
        device: *const ACameraDevice,
        template: c_int,
        out: *mut *mut ACaptureRequest,
    ) -> camera_status_t;
    pub fn ACameraDevice_createCaptureSession(
        device: *mut ACameraDevice,
        outputs: *const ACaptureSessionOutputContainer,
        callbacks: *const ACameraCaptureSession_stateCallbacks,
        out: *mut *mut ACameraCaptureSession,
    ) -> camera_status_t;

    pub fn ACaptureSessionOutputContainer_create(
        out: *mut *mut ACaptureSessionOutputContainer,
    ) -> camera_status_t;
    pub fn ACaptureSessionOutputContainer_free(container: *mut ACaptureSessionOutputContainer);
    pub fn ACaptureSessionOutputContainer_add(
        container: *mut ACaptureSessionOutputContainer,
        output: *const ACaptureSessionOutput,
    ) -> camera_status_t;
    pub fn ACaptureSessionOutput_create(
        window: *mut ANativeWindow,
        out: *mut *mut ACaptureSessionOutput,
    ) -> camera_status_t;
    pub fn ACaptureSessionOutput_free(output: *mut ACaptureSessionOutput);

    pub fn ACameraOutputTarget_create(
        window: *mut ANativeWindow,
        out: *mut *mut ACameraOutputTarget,
    ) -> camera_status_t;
    pub fn ACameraOutputTarget_free(target: *mut ACameraOutputTarget);
    pub fn ACaptureRequest_addTarget(
        request: *mut ACaptureRequest,
        target: *const ACameraOutputTarget,
    ) -> camera_status_t;
    pub fn ACaptureRequest_getConstEntry(
        request: *const ACaptureRequest,
        tag: u32,
        entry: *mut ACameraMetadata_const_entry,
    ) -> camera_status_t;
    pub fn ACaptureRequest_free(request: *mut ACaptureRequest);

    pub fn ACameraCaptureSession_setRepeatingRequest(
        session: *mut ACameraCaptureSession,
        callbacks: *mut c_void,
        count: c_int,
        requests: *mut *mut ACaptureRequest,
        sequence: *mut c_int,
    ) -> camera_status_t;
    pub fn ACameraCaptureSession_close(session: *mut ACameraCaptureSession);
}

pub type media_status_t = c_int;
pub const AMEDIA_OK: media_status_t = 0;

#[link(name = "mediandk")]
extern "C" {
    pub fn AImageReader_new(
        width: i32,
        height: i32,
        format: i32,
        max_images: i32,
        out: *mut *mut AImageReader,
    ) -> media_status_t;
    pub fn AImageReader_delete(reader: *mut AImageReader);
    pub fn AImageReader_getWindow(
        reader: *mut AImageReader,
        out: *mut *mut ANativeWindow,
    ) -> media_status_t;
    pub fn AImageReader_setImageListener(
        reader: *mut AImageReader,
        listener: *mut AImageReader_ImageListener,
    ) -> media_status_t;
    pub fn AImageReader_acquireLatestImage(
        reader: *mut AImageReader,
        out: *mut *mut AImage,
    ) -> media_status_t;

    pub fn AImage_delete(image: *mut AImage);
    pub fn AImage_getWidth(image: *const AImage, out: *mut i32) -> media_status_t;
    pub fn AImage_getHeight(image: *const AImage, out: *mut i32) -> media_status_t;
    pub fn AImage_getPlanePixelStride(
        image: *const AImage,
        plane: c_int,
        out: *mut i32,
    ) -> media_status_t;
    pub fn AImage_getPlaneRowStride(
        image: *const AImage,
        plane: c_int,
        out: *mut i32,
    ) -> media_status_t;
    pub fn AImage_getPlaneData(
        image: *const AImage,
        plane: c_int,
        data: *mut *mut u8,
        len: *mut c_int,
    ) -> media_status_t;
}
