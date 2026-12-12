//! 用 DXGI Desktop Duplication 提供材质底片。像素留在本机，只读回岛体区域。
use windows::core::{Error, Interface, Result};
use windows::Win32::Foundation::{E_FAIL, HMODULE};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_TYPE, DXGI_FORMAT_B8G8R8A8_UNORM,
    DXGI_MODE_ROTATION, DXGI_MODE_ROTATION_IDENTITY,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput, IDXGIOutput1, IDXGIOutput6,
    IDXGIOutputDuplication, IDXGIResource, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_NOT_FOUND,
    DXGI_ERROR_UNSUPPORTED, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
};

use super::{read_texture, Monitor, ScreenRect};

pub(super) struct Duplication {
    pub(super) monitor: Monitor,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    session: IDXGIOutputDuplication,
    latest: Option<ID3D11Texture2D>,
    staging: Option<((i32, i32), ID3D11Texture2D)>,
}

impl Duplication {
    pub(super) fn new(monitor: Monitor) -> Result<Self> {
        let (adapter, output) = output_for(monitor)?;
        let desc = unsafe { output.GetDesc()? };
        let color_space = output
            .cast::<IDXGIOutput6>()
            .ok()
            .map(|output| unsafe { output.GetDesc1() }.map(|desc| desc.ColorSpace))
            .transpose()?;
        if !supports_mode(desc.Rotation, color_space) {
            return Err(Error::from(DXGI_ERROR_UNSUPPORTED));
        }

        let mut device = None;
        let mut context = None;
        // DuplicateOutput 要求 D3D11 设备与目标显示器使用同一适配器。
        unsafe {
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
        }
        let device = device.ok_or(E_FAIL)?;
        let context = context.ok_or(E_FAIL)?;
        let session = unsafe { output.cast::<IDXGIOutput1>()?.DuplicateOutput(&device)? };
        Ok(Self {
            monitor,
            device,
            context,
            session,
            latest: None,
            staging: None,
        })
    }

    pub(super) fn read(
        &mut self,
        rect: ScreenRect,
        src_box: &D3D11_BOX,
        recrop: bool,
    ) -> Result<Option<Vec<u8>>> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;
        let fresh = match unsafe { self.session.AcquireNextFrame(0, &mut info, &mut resource) } {
            Ok(()) => {
                let fresh = info.LastPresentTime != 0 || self.latest.is_none();
                let copied = if fresh {
                    self.cache_frame(resource)
                } else {
                    Ok(())
                };
                // 每一次成功获取都需要释放帧，包括鼠标事件和复制失败。
                let released = unsafe { self.session.ReleaseFrame() };
                copied?;
                released?;
                fresh
            }
            Err(error) if error.code() == DXGI_ERROR_WAIT_TIMEOUT => false,
            Err(error) => return Err(error),
        };
        let Some(texture) = self.latest.as_ref().filter(|_| fresh || recrop) else {
            return Ok(None);
        };
        read_texture(
            &self.device,
            &self.context,
            &mut self.staging,
            texture,
            rect,
            src_box,
        )
        .map(Some)
    }

    fn cache_frame(&mut self, resource: Option<IDXGIResource>) -> Result<()> {
        let texture = resource.ok_or(E_FAIL)?.cast::<ID3D11Texture2D>()?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };
        if desc.Width != self.monitor.bounds.width as u32
            || desc.Height != self.monitor.bounds.height as u32
        {
            return Err(Error::from(DXGI_ERROR_ACCESS_LOST));
        }
        if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
            return Err(Error::from(DXGI_ERROR_UNSUPPORTED));
        }
        if self.latest.is_none() {
            // 保留一张 GPU 底片，静止桌面也能随着岛体展开重新裁剪。
            let cache = D3D11_TEXTURE2D_DESC {
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: 0,
                CPUAccessFlags: 0,
                MiscFlags: 0,
                ..desc
            };
            unsafe {
                self.device
                    .CreateTexture2D(&cache, None, Some(&mut self.latest))?
            };
        }
        let latest = self.latest.as_ref().ok_or(E_FAIL)?;
        unsafe { self.context.CopyResource(latest, &texture) };
        Ok(())
    }
}

fn output_for(monitor: Monitor) -> Result<(IDXGIAdapter1, IDXGIOutput)> {
    let factory = unsafe { CreateDXGIFactory1::<IDXGIFactory1>()? };
    for index in 0.. {
        let adapter = match unsafe { factory.EnumAdapters1(index) } {
            Ok(adapter) => adapter,
            Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(error) => return Err(error),
        };
        for index in 0.. {
            let output = match unsafe { adapter.EnumOutputs(index) } {
                Ok(output) => output,
                Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(error) => return Err(error),
            };
            let desc = unsafe { output.GetDesc()? };
            if desc.Monitor == monitor.handle && desc.AttachedToDesktop.as_bool() {
                return Ok((adapter, output));
            }
        }
    }
    Err(Error::from(DXGI_ERROR_NOT_FOUND))
}

fn supports_mode(rotation: DXGI_MODE_ROTATION, color_space: Option<DXGI_COLOR_SPACE_TYPE>) -> bool {
    // 保持原有的旋转显示器和 HDR 取样行为。
    rotation == DXGI_MODE_ROTATION_IDENTITY
        && color_space.is_none_or(|space| space == DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_MODE_ROTATION_ROTATE90,
    };

    #[test]
    fn dxgi_material_uses_wgc_for_rotation_and_hdr() {
        assert!(supports_mode(
            DXGI_MODE_ROTATION_IDENTITY,
            Some(DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709)
        ));
        assert!(supports_mode(DXGI_MODE_ROTATION_IDENTITY, None));
        assert!(!supports_mode(DXGI_MODE_ROTATION_ROTATE90, None));
        assert!(!supports_mode(
            DXGI_MODE_ROTATION_IDENTITY,
            Some(DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020)
        ));
    }
}
