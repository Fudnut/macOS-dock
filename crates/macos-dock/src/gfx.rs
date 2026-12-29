//! Native Windows 11 `Windows.UI.Composition` Liquid Glass + Direct2D 1.1 / DirectWrite renderer.
//!
//! Renders true hardware frosted glass (`CreateHostBackdropBrush` + `DWMWA_USE_HOSTBACKDROPBRUSH`)
//! clipped to smooth anti-aliased rounded pills (either 1 Unified macOS pill or 3 Floating Islands)
//! across all 4 screen edges (`Bottom`, `Top`, `Left`, `Right`), plus a crisp Direct2D foreground
//! surface for magnified icons, shadows, running indicators, system tray icons, volume/network
//! controls, clock/date, and floating hover captions.

use anyhow::{Context, Result};
use dock_core::geometry::{DockEdge, RectF};
use dock_core::model::DockItem;
use dock_win::icons::IconBitmap;
use dock_win::sysinfo::SystemStatus;
use dock_win::tray_host::TrayIconEntry;
use windows::Foundation::{Size, TimeSpan};
use windows::Graphics::DirectX::{DirectXAlphaMode, DirectXPixelFormat};
use windows::UI::Color;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{
    AnimationIterationBehavior, CompositionColorSpace, CompositionDrawingSurface,
    CompositionGraphicsDevice, CompositionLinearGradientBrush, CompositionRoundedRectangleGeometry,
    CompositionStretch, CompositionSurfaceBrush, Compositor, ContainerVisual, ShapeVisual,
    SpriteVisual, Vector2KeyFrameAnimation,
};
use windows::Win32::Foundation::{HMODULE, HWND, POINT};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_PROPERTIES1, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
    D2D1_ELLIPSE, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, D2D1_ROUNDED_RECT, D2D1CreateDevice,
    ID2D1Device, ID2D1DeviceContext,
};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_METRICS, DWRITE_WORD_WRAPPING_NO_WRAP,
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
};
use windows::Win32::Graphics::Dwm::{DWMWA_USE_HOSTBACKDROPBRUSH, DwmSetWindowAttribute};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::WinRT::Composition::{
    ICompositionDrawingSurfaceInterop, ICompositorDesktopInterop, ICompositorInterop,
};
use windows::Win32::System::WinRT::{
    CreateDispatcherQueueController, DQTAT_COM_STA, DQTYPE_THREAD_CURRENT, DispatcherQueueOptions,
};
use windows::core::{BOOL, Interface, h, w};
use windows_numerics::{Matrix3x2, Vector2, Vector3};

use crate::app::{HitTarget, RenderedSlot};

const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color {
    Color {
        A: a,
        R: r,
        G: g,
        B: b,
    }
}

const fn d2d_rgba(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}

const fn v2(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}

const fn v3(x: f32, y: f32, z: f32) -> Vector3 {
    Vector3 { X: x, Y: y, Z: z }
}

/// Direction of specular glass sheen across the pill thickness for all 4 edges.
fn sheen_axis(edge: DockEdge) -> (Vector2, Vector2) {
    match edge {
        DockEdge::Bottom => (v2(0.0, 0.0), v2(0.0, 1.0)),
        DockEdge::Top => (v2(0.0, 1.0), v2(0.0, 0.0)),
        DockEdge::Left => (v2(1.0, 0.0), v2(0.0, 0.0)),
        DockEdge::Right => (v2(0.0, 0.0), v2(1.0, 0.0)),
    }
}

/// Shimmer band start/end coordinates sweeping gently along the dock's long axis.
fn shimmer_sweep(edge: DockEdge) -> (Vector2, Vector2, Vector2, Vector2) {
    if edge.is_vertical() {
        (v2(0.0, -0.6), v2(0.3, -0.1), v2(0.7, 1.1), v2(1.0, 1.6))
    } else {
        (v2(-0.6, 0.0), v2(-0.1, 0.3), v2(1.1, 0.7), v2(1.6, 1.0))
    }
}

struct GlassPill {
    root: ContainerVisual,
    glass_clip: CompositionRoundedRectangleGeometry,
    rim_visual: ShapeVisual,
    rim_geom: CompositionRoundedRectangleGeometry,
    bevel_geom: CompositionRoundedRectangleGeometry,
    shimmer_brush: Option<CompositionLinearGradientBrush>,
    shimmer_start: Option<Vector2KeyFrameAnimation>,
    shimmer_end: Option<Vector2KeyFrameAnimation>,
    shimmer_running: bool,
    visible: bool,
}

impl GlassPill {
    fn new(
        compositor: &Compositor,
        light_theme: bool,
        edge: DockEdge,
        radius: f32,
        enable_shimmer: bool,
    ) -> Result<Self> {
        let root = compositor.CreateContainerVisual()?;

        // Clipped glass container.
        let glass = compositor.CreateContainerVisual()?;
        glass.SetRelativeSizeAdjustment(v2(1.0, 1.0))?;
        let glass_clip = compositor.CreateRoundedRectangleGeometry()?;
        glass_clip.SetCornerRadius(v2(radius, radius))?;
        glass.SetClip(&compositor.CreateGeometricClipWithGeometry(&glass_clip)?)?;

        // Layer 1: Live Windows 11 DWM Host Backdrop Blur (frosted glass).
        if let Ok(backdrop) = compositor.CreateHostBackdropBrush() {
            let bg_sprite = compositor.CreateSpriteVisual()?;
            bg_sprite.SetRelativeSizeAdjustment(v2(1.0, 1.0))?;
            bg_sprite.SetBrush(&backdrop)?;
            glass.Children()?.InsertAtTop(&bg_sprite)?;
        }

        // Layer 2: Translucent Sonoma/Sequoia adaptive tint.
        let tint_color = if light_theme {
            rgba(246, 248, 252, 165)
        } else {
            rgba(22, 23, 28, 152)
        };
        let tint_sprite = compositor.CreateSpriteVisual()?;
        tint_sprite.SetRelativeSizeAdjustment(v2(1.0, 1.0))?;
        tint_sprite.SetBrush(&compositor.CreateColorBrushWithColor(tint_color)?)?;
        glass.Children()?.InsertAtTop(&tint_sprite)?;

        // Layer 3: Directional specular glass highlight along the inward edge.
        let sheen = compositor.CreateLinearGradientBrush()?;
        let (s_start, s_end) = sheen_axis(edge);
        sheen.SetStartPoint(s_start)?;
        sheen.SetEndPoint(s_end)?;
        let sheen_alpha = if light_theme { 86 } else { 42 };
        let stops = sheen.ColorStops()?;
        stops.Append(&compositor.CreateColorGradientStopWithOffsetAndColor(
            0.0,
            rgba(255, 255, 255, sheen_alpha),
        )?)?;
        stops.Append(&compositor.CreateColorGradientStopWithOffsetAndColor(
            0.22,
            rgba(255, 255, 255, 0),
        )?)?;
        let sheen_sprite = compositor.CreateSpriteVisual()?;
        sheen_sprite.SetRelativeSizeAdjustment(v2(1.0, 1.0))?;
        sheen_sprite.SetBrush(&sheen)?;
        glass.Children()?.InsertAtTop(&sheen_sprite)?;

        // Layer 4: Subtle hardware-composited living shimmer sweep.
        let (shimmer_brush, shimmer_start, shimmer_end) = if enable_shimmer {
            let sweep_sprite = compositor.CreateSpriteVisual()?;
            sweep_sprite.SetRelativeSizeAdjustment(v2(1.0, 1.0))?;
            let brush = compositor.CreateLinearGradientBrush()?;
            let (s0, e0, s1, e1) = shimmer_sweep(edge);
            brush.SetStartPoint(s0)?;
            brush.SetEndPoint(e0)?;
            let peak = if light_theme { 34 } else { 20 };
            let st = brush.ColorStops()?;
            st.Append(&compositor.CreateColorGradientStopWithOffsetAndColor(0.0, rgba(255, 255, 255, 0))?)?;
            st.Append(&compositor.CreateColorGradientStopWithOffsetAndColor(0.38, rgba(255, 255, 255, 0))?)?;
            st.Append(&compositor.CreateColorGradientStopWithOffsetAndColor(0.50, rgba(255, 255, 255, peak))?)?;
            st.Append(&compositor.CreateColorGradientStopWithOffsetAndColor(0.62, rgba(255, 255, 255, 0))?)?;
            st.Append(&compositor.CreateColorGradientStopWithOffsetAndColor(1.0, rgba(255, 255, 255, 0))?)?;
            sweep_sprite.SetBrush(&brush)?;
            glass.Children()?.InsertAtTop(&sweep_sprite)?;

            let dur = TimeSpan { Duration: 54_000_000 }; // 5.4s gentle sweep
            let anim_s = compositor.CreateVector2KeyFrameAnimation()?;
            anim_s.InsertKeyFrame(0.0, s0)?;
            anim_s.InsertKeyFrame(1.0, s1)?;
            anim_s.SetDuration(dur)?;
            anim_s.SetIterationBehavior(AnimationIterationBehavior::Forever)?;

            let anim_e = compositor.CreateVector2KeyFrameAnimation()?;
            anim_e.InsertKeyFrame(0.0, e0)?;
            anim_e.InsertKeyFrame(1.0, e1)?;
            anim_e.SetDuration(dur)?;
            anim_e.SetIterationBehavior(AnimationIterationBehavior::Forever)?;

            (Some(brush), Some(anim_s), Some(anim_e))
        } else {
            (None, None, None)
        };

        root.Children()?.InsertAtTop(&glass)?;

        // Layer 5: Specular outer rim & subtle inner lens bevel.
        let stroke = 1.25_f32;
        let rim_brush = compositor.CreateLinearGradientBrush()?;
        rim_brush.SetStartPoint(v2(0.0, 0.0))?;
        rim_brush.SetEndPoint(v2(1.0, 1.0))?;
        rim_brush.SetInterpolationSpace(CompositionColorSpace::RgbLinear)?;
        let rim_alphas: [u8; 4] = if light_theme {
            [170, 95, 70, 130]
        } else {
            [105, 48, 34, 72]
        };
        let rstops = rim_brush.ColorStops()?;
        for (at, a) in [0.0, 0.35, 0.65, 1.0].into_iter().zip(rim_alphas) {
            rstops.Append(&compositor.CreateColorGradientStopWithOffsetAndColor(
                at,
                rgba(255, 255, 255, a),
            )?)?;
        }

        let rim_geom = compositor.CreateRoundedRectangleGeometry()?;
        rim_geom.SetOffset(v2(stroke * 0.5, stroke * 0.5))?;
        rim_geom.SetCornerRadius(v2((radius - stroke * 0.5).max(0.0), (radius - stroke * 0.5).max(0.0)))?;
        let rim_shape = compositor.CreateSpriteShapeWithGeometry(&rim_geom)?;
        rim_shape.SetStrokeBrush(&rim_brush)?;
        rim_shape.SetStrokeThickness(stroke)?;

        // Inner subtle dark border for crisp separation on bright wallpapers.
        let bevel_inset = stroke + 0.75;
        let bevel_geom = compositor.CreateRoundedRectangleGeometry()?;
        bevel_geom.SetOffset(v2(bevel_inset, bevel_inset))?;
        bevel_geom.SetCornerRadius(v2((radius - bevel_inset).max(0.0), (radius - bevel_inset).max(0.0)))?;
        let bevel_shape = compositor.CreateSpriteShapeWithGeometry(&bevel_geom)?;
        let bevel_color = if light_theme {
            rgba(0, 0, 0, 26)
        } else {
            rgba(0, 0, 0, 68)
        };
        bevel_shape.SetStrokeBrush(&compositor.CreateColorBrushWithColor(bevel_color)?)?;
        bevel_shape.SetStrokeThickness(1.0)?;

        let rim_visual = compositor.CreateShapeVisual()?;
        rim_visual.Shapes()?.Append(&bevel_shape)?;
        rim_visual.Shapes()?.Append(&rim_shape)?;
        root.Children()?.InsertAtTop(&rim_visual)?;

        root.SetIsVisible(false)?;

        Ok(Self {
            root,
            glass_clip,
            rim_visual,
            rim_geom,
            bevel_geom,
            shimmer_brush,
            shimmer_start,
            shimmer_end,
            shimmer_running: false,
            visible: false,
        })
    }

    fn update(&mut self, rect: Option<RectF>, radius: f32, run_shimmer: bool) -> Result<()> {
        let Some(r) = rect else {
            if self.visible {
                self.root.SetIsVisible(false)?;
                self.visible = false;
            }
            self.set_shimmer(false)?;
            return Ok(());
        };
        if !self.visible {
            self.root.SetIsVisible(true)?;
            self.visible = true;
        }
        let rad = radius.min(r.w * 0.5).min(r.h * 0.5).max(4.0);
        let size = v2(r.w.max(1.0), r.h.max(1.0));
        self.root.SetOffset(v3(r.x, r.y, 0.0))?;
        self.root.SetSize(size)?;
        self.glass_clip.SetSize(size)?;
        self.glass_clip.SetCornerRadius(v2(rad, rad))?;
        self.rim_visual.SetSize(size)?;
        self.rim_geom
            .SetSize(v2((size.X - 1.25).max(0.0), (size.Y - 1.25).max(0.0)))?;
        self.rim_geom
            .SetCornerRadius(v2((rad - 0.625).max(0.0), (rad - 0.625).max(0.0)))?;
        self.bevel_geom
            .SetSize(v2((size.X - 4.0).max(0.0), (size.Y - 4.0).max(0.0)))?;
        self.bevel_geom
            .SetCornerRadius(v2((rad - 2.0).max(0.0), (rad - 2.0).max(0.0)))?;
        self.set_shimmer(run_shimmer)?;
        Ok(())
    }

    fn set_shimmer(&mut self, run: bool) -> Result<()> {
        if run == self.shimmer_running {
            return Ok(());
        }
        if let (Some(brush), Some(s), Some(e)) =
            (&self.shimmer_brush, &self.shimmer_start, &self.shimmer_end)
        {
            if run {
                brush.StartAnimation(h!("StartPoint"), s)?;
                brush.StartAnimation(h!("EndPoint"), e)?;
            } else {
                brush.StopAnimation(h!("StartPoint"))?;
                brush.StopAnimation(h!("EndPoint"))?;
            }
            self.shimmer_running = run;
        }
        Ok(())
    }
}

/// Everything rendered onto the Direct2D foreground overlay in one frame.
pub struct FrameDraw<'a> {
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    pub edge: DockEdge,
    pub light_theme: bool,
    pub corner_radius: f32,
    pub shimmer: bool,
    pub visible: bool,
    pub left_pill: Option<RectF>,
    pub middle_pill: RectF,
    pub right_pill: Option<RectF>,
    pub start_btn: Option<RectF>,
    pub search_btn: Option<RectF>,
    pub slots: &'a [RenderedSlot],
    pub items: &'a [DockItem],
    pub item_bitmaps: &'a [Option<&'a IconBitmap>],
    pub dragging_slot: Option<(usize, f32, f32)>,
    pub tray_icons: &'a [(RectF, &'a TrayIconEntry)],
    pub tray_overflow_btn: Option<RectF>,
    pub volume_btn: Option<RectF>,
    pub network_btn: Option<RectF>,
    pub clock_rect: Option<RectF>,
    pub settings_btn: Option<RectF>,
    pub status: &'a SystemStatus,
    pub hovered: Option<HitTarget>,
    pub hover_caption: Option<(&'a str, RectF)>,
}

/// Complete WinRT Composition + D2D1/DirectWrite rendering engine bound to the dock HWND.
pub struct DockRenderer {
    _dispatcher: windows::System::DispatcherQueueController,
    compositor: Compositor,
    _target: DesktopWindowTarget,
    root: ContainerVisual,
    graphics: CompositionGraphicsDevice,
    _d3d: ID3D11Device,
    _d2d: ID2D1Device,
    dwrite: IDWriteFactory,
    left_glass: GlassPill,
    middle_glass: GlassPill,
    right_glass: GlassPill,
    overlay_visual: SpriteVisual,
    overlay_surface: Option<CompositionDrawingSurface>,
    overlay_brush: Option<CompositionSurfaceBrush>,
    surface_size: (u32, u32),
    built_light_theme: bool,
    built_edge: DockEdge,
    built_shimmer: bool,
    hwnd: HWND,
}

impl DockRenderer {
    pub fn new(hwnd: HWND, light_theme: bool, edge: DockEdge, radius: f32, shimmer: bool) -> Result<Self> {
        // Opt into Windows 11 DWM Host Backdrop Brush for true live desktop frosted glass.
        unsafe {
            let enable = BOOL::from(true);
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_HOSTBACKDROPBRUSH,
                (&raw const enable).cast(),
                size_of_val(&enable) as u32,
            );
        }

        let dispatcher = unsafe {
            CreateDispatcherQueueController(DispatcherQueueOptions {
                dwSize: size_of::<DispatcherQueueOptions>() as u32,
                threadType: DQTYPE_THREAD_CURRENT,
                apartmentType: DQTAT_COM_STA,
            })
            .context("CreateDispatcherQueueController")?
        };

        let compositor = Compositor::new().context("Compositor::new")?;
        let desktop_interop: ICompositorDesktopInterop = compositor.cast()?;
        let target = unsafe { desktop_interop.CreateDesktopWindowTarget(hwnd, true)? };

        let d3d = create_d3d11_device()?;
        let dxgi: IDXGIDevice = d3d.cast()?;
        let d2d = unsafe { D2D1CreateDevice(&dxgi, None)? };
        let comp_interop: ICompositorInterop = compositor.cast()?;
        let graphics = unsafe { comp_interop.CreateGraphicsDevice(&d2d)? };
        let dwrite: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };

        let root = compositor.CreateContainerVisual()?;
        root.SetRelativeSizeAdjustment(v2(1.0, 1.0))?;
        target.SetRoot(&root)?;

        let left_glass = GlassPill::new(&compositor, light_theme, edge, radius, shimmer)?;
        let middle_glass = GlassPill::new(&compositor, light_theme, edge, radius, shimmer)?;
        let right_glass = GlassPill::new(&compositor, light_theme, edge, radius, shimmer)?;

        root.Children()?.InsertAtTop(&left_glass.root)?;
        root.Children()?.InsertAtTop(&middle_glass.root)?;
        root.Children()?.InsertAtTop(&right_glass.root)?;

        let overlay_visual = compositor.CreateSpriteVisual()?;
        overlay_visual.SetRelativeSizeAdjustment(v2(1.0, 1.0))?;
        root.Children()?.InsertAtTop(&overlay_visual)?;

        Ok(Self {
            _dispatcher: dispatcher,
            compositor,
            _target: target,
            root,
            graphics,
            _d3d: d3d,
            _d2d: d2d,
            dwrite,
            left_glass,
            middle_glass,
            right_glass,
            overlay_visual,
            overlay_surface: None,
            overlay_brush: None,
            surface_size: (0, 0),
            built_light_theme: light_theme,
            built_edge: edge,
            built_shimmer: shimmer,
            hwnd,
        })
    }

    fn rebuild_glass_if_needed(
        &mut self,
        light_theme: bool,
        edge: DockEdge,
        radius: f32,
        shimmer: bool,
    ) -> Result<()> {
        if self.built_light_theme == light_theme
            && self.built_edge == edge
            && self.built_shimmer == shimmer
        {
            return Ok(());
        }
        let children = self.root.Children()?;
        children.Remove(&self.left_glass.root)?;
        children.Remove(&self.middle_glass.root)?;
        children.Remove(&self.right_glass.root)?;

        unsafe {
            let enable = BOOL::from(true);
            let _ = DwmSetWindowAttribute(
                self.hwnd,
                DWMWA_USE_HOSTBACKDROPBRUSH,
                (&raw const enable).cast(),
                size_of_val(&enable) as u32,
            );
        }

        self.left_glass = GlassPill::new(&self.compositor, light_theme, edge, radius, shimmer)?;
        self.middle_glass = GlassPill::new(&self.compositor, light_theme, edge, radius, shimmer)?;
        self.right_glass = GlassPill::new(&self.compositor, light_theme, edge, radius, shimmer)?;

        children.InsertAtBottom(&self.right_glass.root)?;
        children.InsertAtBottom(&self.middle_glass.root)?;
        children.InsertAtBottom(&self.left_glass.root)?;

        self.built_light_theme = light_theme;
        self.built_edge = edge;
        self.built_shimmer = shimmer;
        Ok(())
    }

    fn ensure_surface(&mut self, w: u32, h: u32) -> Result<&CompositionDrawingSurface> {
        let w = w.max(1);
        let h = h.max(1);
        if self.overlay_surface.is_none() || self.surface_size != (w, h) {
            let surface = self.graphics.CreateDrawingSurface(
                Size {
                    Width: w as f32,
                    Height: h as f32,
                },
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                DirectXAlphaMode::Premultiplied,
            )?;
            let brush = self.compositor.CreateSurfaceBrushWithSurface(&surface)?;
            brush.SetStretch(CompositionStretch::None)?;
            brush.SetHorizontalAlignmentRatio(0.0)?;
            brush.SetVerticalAlignmentRatio(0.0)?;
            self.overlay_visual.SetBrush(&brush)?;
            self.overlay_surface = Some(surface);
            self.overlay_brush = Some(brush);
            self.surface_size = (w, h);
        }
        Ok(self.overlay_surface.as_ref().expect("surface exists"))
    }

    /// Renders a complete frame of the glass pills and Direct2D icons/tray/clock overlay.
    pub fn render(&mut self, f: &FrameDraw<'_>) -> Result<()> {
        let rad_px = f.corner_radius * f.scale;
        self.rebuild_glass_if_needed(f.light_theme, f.edge, rad_px, f.shimmer)?;

        self.left_glass
            .update(f.left_pill, rad_px, f.visible && f.shimmer)?;
        self.middle_glass
            .update(Some(f.middle_pill), rad_px, f.visible && f.shimmer)?;
        self.right_glass
            .update(f.right_pill, rad_px, f.visible && f.shimmer)?;

        let surface = self.ensure_surface(f.width, f.height)?.clone();
        let interop: ICompositionDrawingSurfaceInterop = surface.cast()?;
        let mut offset = POINT::default();

        unsafe {
            // ICompositionDrawingSurfaceInterop::BeginDraw/EndDraw already manages ID2D1DeviceContext::BeginDraw/EndDraw.
            let dc: ID2D1DeviceContext = interop.BeginDraw(None, &mut offset)?;
            dc.SetDpi(96.0, 96.0);
            dc.SetTransform(&Matrix3x2::identity());
            let result = self.paint_d2d(&dc, offset, f);
            let end_comp = interop.EndDraw();
            result?;
            end_comp?;
        }
        Ok(())
    }

    fn paint_d2d(&self, dc: &ID2D1DeviceContext, offset: POINT, f: &FrameDraw<'_>) -> Result<()> {
        let ox = offset.x as f32;
        let oy = offset.y as f32;
        let s = f.scale;

        let ink = if f.light_theme {
            d2d_rgba(0.07, 0.08, 0.10, 0.92)
        } else {
            d2d_rgba(0.96, 0.97, 0.99, 0.94)
        };
        let ink_muted = if f.light_theme {
            d2d_rgba(0.12, 0.14, 0.18, 0.62)
        } else {
            d2d_rgba(0.85, 0.88, 0.94, 0.66)
        };
        let hover_fill = if f.light_theme {
            d2d_rgba(0.0, 0.0, 0.0, 0.09)
        } else {
            d2d_rgba(1.0, 1.0, 1.0, 0.14)
        };
        let divider_col = if f.light_theme {
            d2d_rgba(0.0, 0.0, 0.0, 0.18)
        } else {
            d2d_rgba(1.0, 1.0, 1.0, 0.20)
        };

        unsafe {
            dc.Clear(Some(&d2d_rgba(0.0, 0.0, 0.0, 0.0)));

            let ink_brush = dc.CreateSolidColorBrush(&ink, None)?;
            let muted_brush = dc.CreateSolidColorBrush(&ink_muted, None)?;
            let hover_brush = dc.CreateSolidColorBrush(&hover_fill, None)?;
            let div_brush = dc.CreateSolidColorBrush(&divider_col, None)?;
            let shadow_brush = dc.CreateSolidColorBrush(&d2d_rgba(0.0, 0.0, 0.0, 0.26), None)?;
            let dot_active = dc.CreateSolidColorBrush(
                &if f.light_theme {
                    d2d_rgba(0.10, 0.45, 0.95, 0.95)
                } else {
                    d2d_rgba(0.45, 0.78, 1.0, 0.98)
                },
                None,
            )?;
            let dot_running = dc.CreateSolidColorBrush(
                &if f.light_theme {
                    d2d_rgba(0.15, 0.18, 0.22, 0.70)
                } else {
                    d2d_rgba(0.95, 0.97, 1.0, 0.78)
                },
                None,
            )?;

            // 1. Start & Search buttons
            if let Some(rc) = f.start_btn {
                if f.hovered == Some(HitTarget::StartButton) {
                    draw_round_rect(dc, rc, ox, oy, 9.0 * s, &hover_brush);
                }
                draw_windows_logo(dc, rc, ox, oy, s, &ink_brush);
            }
            if let Some(rc) = f.search_btn {
                if f.hovered == Some(HitTarget::SearchButton) {
                    draw_round_rect(dc, rc, ox, oy, 9.0 * s, &hover_brush);
                }
                draw_search_glyph(dc, rc, ox, oy, s, &ink_brush);
            }

            // Dividers inside Unified pill separating Left / Middle / Right sections
            if f.left_pill.is_none() {
                if let Some(sb) = f.search_btn.or(f.start_btn) {
                    draw_section_divider(dc, f.middle_pill, sb, true, f.edge, ox, oy, s, &div_brush);
                }
                if let Some(first_right) = f
                    .tray_icons
                    .first()
                    .map(|(r, _)| *r)
                    .or(f.tray_overflow_btn)
                    .or(f.volume_btn)
                    .or(f.clock_rect)
                {
                    draw_section_divider(
                        dc,
                        f.middle_pill,
                        first_right,
                        false,
                        f.edge,
                        ox,
                        oy,
                        s,
                        &div_brush,
                    );
                }
            }

            // 2. App & Place icons (render non-dragged first, dragged on top)
            for (idx, (slot, item)) in f.slots.iter().zip(f.items).enumerate() {
                if f.dragging_slot.is_some_and(|(di, _, _)| di == idx) {
                    continue;
                }
                match item {
                    DockItem::Separator => {
                        let r = slot.rect;
                        let sep = if f.edge.is_vertical() {
                            D2D_RECT_F {
                                left: ox + r.x + r.w * 0.16,
                                top: oy + r.center_y() - 0.75 * s,
                                right: ox + r.right() - r.w * 0.16,
                                bottom: oy + r.center_y() + 0.75 * s,
                            }
                        } else {
                            D2D_RECT_F {
                                left: ox + r.center_x() - 0.75 * s,
                                top: oy + r.y + r.h * 0.16,
                                right: ox + r.center_x() + 0.75 * s,
                                bottom: oy + r.bottom() - r.h * 0.16,
                            }
                        };
                        dc.FillRectangle(&sep, &div_brush);
                    }
                    DockItem::App(app) => {
                        let bmp = f.item_bitmaps.get(idx).and_then(|o| *o);
                        draw_dock_icon(
                            dc,
                            &self.dwrite,
                            slot.rect,
                            ox,
                            oy,
                            s,
                            bmp,
                            &app.name,
                            1.0,
                            &shadow_brush,
                            &ink_brush,
                        )?;
                        if app.is_running() {
                            draw_running_indicator(
                                dc,
                                slot.rect,
                                f.middle_pill,
                                f.edge,
                                app.is_foreground,
                                ox,
                                oy,
                                s,
                                if app.is_foreground {
                                    &dot_active
                                } else {
                                    &dot_running
                                },
                            );
                        }
                    }
                    DockItem::Place(place) => {
                        let bmp = f.item_bitmaps.get(idx).and_then(|o| *o);
                        draw_dock_icon(
                            dc,
                            &self.dwrite,
                            slot.rect,
                            ox,
                            oy,
                            s,
                            bmp,
                            place.name(),
                            1.0,
                            &shadow_brush,
                            &ink_brush,
                        )?;
                    }
                }
            }

            // Draw dragged icon floating smoothly on top
            if let Some((drag_idx, dx, dy)) = f.dragging_slot
                && let Some(slot) = f.slots.get(drag_idx)
                && let Some(item) = f.items.get(drag_idx)
            {
                let mut r = slot.rect;
                r.x = dx - r.w * 0.5;
                r.y = dy - r.h * 0.5;
                let bmp = f.item_bitmaps.get(drag_idx).and_then(|o| *o);
                draw_dock_icon(
                    dc,
                    &self.dwrite,
                    r,
                    ox,
                    oy,
                    s,
                    bmp,
                    item.label(),
                    0.88,
                    &shadow_brush,
                    &ink_brush,
                )?;
            }

            // 3. System Tray Icons & Overflow Chevron
            for (i, (rc, entry)) in f.tray_icons.iter().enumerate() {
                if f.hovered == Some(HitTarget::TrayIcon(i)) {
                    draw_round_rect(dc, *rc, ox, oy, 6.0 * s, &hover_brush);
                }
                if let Some(bmp) = &entry.icon {
                    let pad = 3.0 * s;
                    let dest = D2D_RECT_F {
                        left: ox + rc.x + pad,
                        top: oy + rc.y + pad,
                        right: ox + rc.right() - pad,
                        bottom: oy + rc.bottom() - pad,
                    };
                    draw_bitmap(dc, bmp, dest, 1.0)?;
                }
            }
            if let Some(rc) = f.tray_overflow_btn {
                if f.hovered == Some(HitTarget::TrayOverflow) {
                    draw_round_rect(dc, rc, ox, oy, 6.0 * s, &hover_brush);
                }
                draw_chevron_glyph(dc, rc, f.edge, ox, oy, s, &ink_brush);
            }

            // 4. Volume, Network, Clock & Date, Settings Gear
            if let Some(rc) = f.volume_btn {
                if f.hovered == Some(HitTarget::Volume) {
                    draw_round_rect(dc, rc, ox, oy, 7.0 * s, &hover_brush);
                }
                draw_volume_glyph(
                    dc,
                    rc,
                    f.status.volume_percent,
                    f.status.muted,
                    ox,
                    oy,
                    s,
                    &ink_brush,
                );
            }
            if let Some(rc) = f.network_btn {
                if f.hovered == Some(HitTarget::Network) {
                    draw_round_rect(dc, rc, ox, oy, 7.0 * s, &hover_brush);
                }
                draw_network_glyph(dc, rc, f.status.online, ox, oy, s, &ink_brush, &muted_brush);
            }
            if let Some(rc) = f.clock_rect {
                if f.hovered == Some(HitTarget::Clock) {
                    draw_round_rect(dc, rc, ox, oy, 8.0 * s, &hover_brush);
                }
                draw_clock(
                    dc,
                    &self.dwrite,
                    rc,
                    &f.status.time_text,
                    &f.status.date_text,
                    f.edge.is_vertical(),
                    ox,
                    oy,
                    s,
                    &ink_brush,
                    &muted_brush,
                )?;
            }
            if let Some(rc) = f.settings_btn {
                if f.hovered == Some(HitTarget::Settings) {
                    draw_round_rect(dc, rc, ox, oy, 7.0 * s, &hover_brush);
                }
                draw_gear_glyph(dc, rc, ox, oy, s, &muted_brush);
            }

            // 5. macOS-style floating hover caption pill
            if let Some((text, anchor)) = f.hover_caption
                && !text.is_empty()
            {
                draw_hover_caption(
                    dc,
                    &self.dwrite,
                    text,
                    anchor,
                    f.edge,
                    f.width as f32,
                    f.height as f32,
                    f.light_theme,
                    ox,
                    oy,
                    s,
                )?;
            }
        }
        Ok(())
    }
}

fn create_d3d11_device() -> Result<ID3D11Device> {
    let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
    // Prefer WARP for the 2D drawing surface device (immune to GPU TDR resets and much lower RAM;
    // Windows Composition still hardware-accelerates backdrop blur and surface compositing on the GPU).
    for driver in [D3D_DRIVER_TYPE_WARP, D3D_DRIVER_TYPE_HARDWARE] {
        let mut device = None;
        let hr = unsafe {
            D3D11CreateDevice(
                None,
                driver,
                HMODULE::default(),
                flags,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )
        };
        if hr.is_ok()
            && let Some(d) = device
        {
            return Ok(d);
        }
    }
    anyhow::bail!("Could not initialize Direct3D 11 device")
}

unsafe fn draw_round_rect(
    dc: &ID2D1DeviceContext,
    rc: RectF,
    ox: f32,
    oy: f32,
    r: f32,
    brush: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
) {
    let rr = D2D1_ROUNDED_RECT {
        rect: D2D_RECT_F {
            left: ox + rc.x,
            top: oy + rc.y,
            right: ox + rc.right(),
            bottom: oy + rc.bottom(),
        },
        radiusX: r,
        radiusY: r,
    };
    unsafe {
        dc.FillRoundedRectangle(&rr, brush);
    }
}

unsafe fn draw_bitmap(
    dc: &ID2D1DeviceContext,
    bmp: &IconBitmap,
    dest: D2D_RECT_F,
    opacity: f32,
) -> Result<()> {
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
        ..Default::default()
    };
    unsafe {
        let d2d_bmp = dc.CreateBitmap(
            D2D_SIZE_U {
                width: bmp.width,
                height: bmp.height,
            },
            Some(bmp.bgra.as_ptr().cast()),
            bmp.width * 4,
            &props,
        )?;
        dc.DrawBitmap(
            &d2d_bmp,
            Some(&dest),
            opacity,
            D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
            None,
            None,
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_dock_icon(
    dc: &ID2D1DeviceContext,
    dwrite: &IDWriteFactory,
    rc: RectF,
    ox: f32,
    oy: f32,
    s: f32,
    bmp: Option<&IconBitmap>,
    label: &str,
    opacity: f32,
    shadow_brush: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
    ink_brush: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
) -> Result<()> {
    // Soft ambient shadow ellipse beneath icon.
    let sh = D2D1_ELLIPSE {
        point: v2(ox + rc.center_x(), oy + rc.bottom() - 2.0 * s),
        radiusX: rc.w * 0.34,
        radiusY: 3.2 * s,
    };
    unsafe {
        dc.FillEllipse(&sh, shadow_brush);
    }

    if let Some(b) = bmp {
        let dest = D2D_RECT_F {
            left: ox + rc.x,
            top: oy + rc.y,
            right: ox + rc.right(),
            bottom: oy + rc.bottom(),
        };
        unsafe { draw_bitmap(dc, b, dest, opacity)? };
    } else {
        // Fallback macOS squircle monogram tile if app icon could not be extracted.
        let tile_bg = unsafe { dc.CreateSolidColorBrush(&d2d_rgba(0.26, 0.44, 0.86, 0.90), None)? };
        unsafe { draw_round_rect(dc, rc, ox, oy, rc.w * 0.24, &tile_bg) };
        let ch: String = label.chars().next().unwrap_or('A').to_uppercase().collect();
        let fmt = create_text_format(dwrite, (rc.w * 0.46).max(12.0), true)?;
        let wtext: Vec<u16> = ch.encode_utf16().collect();
        let dest = D2D_RECT_F {
            left: ox + rc.x,
            top: oy + rc.y,
            right: ox + rc.right(),
            bottom: oy + rc.bottom(),
        };
        unsafe {
            dc.DrawText(&wtext, &fmt, &dest, ink_brush, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_running_indicator(
    dc: &ID2D1DeviceContext,
    icon_rc: RectF,
    pill_rc: RectF,
    edge: DockEdge,
    active: bool,
    ox: f32,
    oy: f32,
    s: f32,
    brush: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
) {
    let dot_len = if active { 14.0 * s } else { 4.5 * s };
    let dot_thick = 3.2 * s;
    let margin = 4.0 * s;

    let rect = match edge {
        DockEdge::Bottom => D2D_RECT_F {
            left: ox + icon_rc.center_x() - dot_len * 0.5,
            top: oy + pill_rc.bottom() - margin - dot_thick,
            right: ox + icon_rc.center_x() + dot_len * 0.5,
            bottom: oy + pill_rc.bottom() - margin,
        },
        DockEdge::Top => D2D_RECT_F {
            left: ox + icon_rc.center_x() - dot_len * 0.5,
            top: oy + pill_rc.y + margin,
            right: ox + icon_rc.center_x() + dot_len * 0.5,
            bottom: oy + pill_rc.y + margin + dot_thick,
        },
        DockEdge::Left => D2D_RECT_F {
            left: ox + pill_rc.x + margin,
            top: oy + icon_rc.center_y() - dot_len * 0.5,
            right: ox + pill_rc.x + margin + dot_thick,
            bottom: oy + icon_rc.center_y() + dot_len * 0.5,
        },
        DockEdge::Right => D2D_RECT_F {
            left: ox + pill_rc.right() - margin - dot_thick,
            top: oy + icon_rc.center_y() - dot_len * 0.5,
            right: ox + pill_rc.right() - margin,
            bottom: oy + icon_rc.center_y() + dot_len * 0.5,
        },
    };
    let rr = D2D1_ROUNDED_RECT {
        rect,
        radiusX: dot_thick * 0.5,
        radiusY: dot_thick * 0.5,
    };
    unsafe {
        dc.FillRoundedRectangle(&rr, brush);
    }
}

unsafe fn draw_windows_logo(
    dc: &ID2D1DeviceContext,
    rc: RectF,
    ox: f32,
    oy: f32,
    s: f32,
    brush: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
) {
    let sz = 16.0 * s;
    let gap = 2.0 * s;
    let pane = (sz - gap) * 0.5;
    let x0 = ox + rc.center_x() - sz * 0.5;
    let y0 = oy + rc.center_y() - sz * 0.5;
    let cr = 1.5 * s;
    for (gx, gy) in [(0.0, 0.0), (pane + gap, 0.0), (0.0, pane + gap), (pane + gap, pane + gap)] {
        let rr = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: x0 + gx,
                top: y0 + gy,
                right: x0 + gx + pane,
                bottom: y0 + gy + pane,
            },
            radiusX: cr,
            radiusY: cr,
        };
        unsafe {
            dc.FillRoundedRectangle(&rr, brush);
        }
    }
}

unsafe fn draw_search_glyph(
    dc: &ID2D1DeviceContext,
    rc: RectF,
    ox: f32,
    oy: f32,
    s: f32,
    brush: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
) {
    let cx = ox + rc.center_x() - 1.5 * s;
    let cy = oy + rc.center_y() - 1.5 * s;
    let r = 5.5 * s;
    unsafe {
        dc.DrawEllipse(
            &D2D1_ELLIPSE {
                point: v2(cx, cy),
                radiusX: r,
                radiusY: r,
            },
            brush,
            1.7 * s,
            None,
        );
        dc.DrawLine(
            v2(cx + r * 0.72, cy + r * 0.72),
            v2(cx + r + 3.8 * s, cy + r + 3.8 * s),
            brush,
            1.9 * s,
            None,
        );
    }
}

unsafe fn draw_chevron_glyph(
    dc: &ID2D1DeviceContext,
    rc: RectF,
    edge: DockEdge,
    ox: f32,
    oy: f32,
    s: f32,
    brush: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
) {
    let cx = ox + rc.center_x();
    let cy = oy + rc.center_y();
    let d = 3.5 * s;
    let dir = if edge == DockEdge::Top { 1.0 } else { -1.0 };
    unsafe {
        dc.DrawLine(v2(cx - d, cy - dir * d * 0.5), v2(cx, cy + dir * d * 0.5), brush, 1.5 * s, None);
        dc.DrawLine(v2(cx, cy + dir * d * 0.5), v2(cx + d, cy - dir * d * 0.5), brush, 1.5 * s, None);
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_volume_glyph(
    dc: &ID2D1DeviceContext,
    rc: RectF,
    volume: u8,
    muted: bool,
    ox: f32,
    oy: f32,
    s: f32,
    brush: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
) {
    let cx = ox + rc.center_x();
    let cy = oy + rc.center_y();
    // Speaker body
    let body = D2D_RECT_F {
        left: cx - 7.0 * s,
        top: cy - 3.0 * s,
        right: cx - 3.5 * s,
        bottom: cy + 3.0 * s,
    };
    unsafe {
        dc.FillRectangle(&body, brush);
        // Speaker cone
        dc.DrawLine(v2(cx - 3.5 * s, cy - 3.0 * s), v2(cx + 0.5 * s, cy - 6.0 * s), brush, 1.6 * s, None);
        dc.DrawLine(v2(cx + 0.5 * s, cy - 6.0 * s), v2(cx + 0.5 * s, cy + 6.0 * s), brush, 1.6 * s, None);
        dc.DrawLine(v2(cx + 0.5 * s, cy + 6.0 * s), v2(cx - 3.5 * s, cy + 3.0 * s), brush, 1.6 * s, None);
        if muted || volume == 0 {
            dc.DrawLine(v2(cx + 3.0 * s, cy - 3.0 * s), v2(cx + 7.5 * s, cy + 3.0 * s), brush, 1.5 * s, None);
            dc.DrawLine(v2(cx + 7.5 * s, cy - 3.0 * s), v2(cx + 3.0 * s, cy + 3.0 * s), brush, 1.5 * s, None);
        } else {
            dc.DrawLine(v2(cx + 3.5 * s, cy - 2.5 * s), v2(cx + 3.5 * s, cy + 2.5 * s), brush, 1.5 * s, None);
            if volume >= 50 {
                dc.DrawLine(v2(cx + 6.5 * s, cy - 4.8 * s), v2(cx + 6.5 * s, cy + 4.8 * s), brush, 1.5 * s, None);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_network_glyph(
    dc: &ID2D1DeviceContext,
    rc: RectF,
    online: bool,
    ox: f32,
    oy: f32,
    s: f32,
    ink: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
    muted: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
) {
    let cx = ox + rc.center_x();
    let cy = oy + rc.center_y();
    let b = if online { ink } else { muted };
    unsafe {
        // Stylized 3-bar signal icon
        for (i, h) in [4.0 * s, 7.5 * s, 11.0 * s].into_iter().enumerate() {
            let x = cx - 5.5 * s + i as f32 * 4.5 * s;
            let bar = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: x,
                    top: cy + 5.5 * s - h,
                    right: x + 2.6 * s,
                    bottom: cy + 5.5 * s,
                },
                radiusX: 1.0 * s,
                radiusY: 1.0 * s,
            };
            dc.FillRoundedRectangle(&bar, b);
        }
        if !online {
            dc.DrawLine(v2(cx - 6.0 * s, cy - 6.0 * s), v2(cx + 6.0 * s, cy + 6.0 * s), ink, 1.5 * s, None);
        }
    }
}

unsafe fn draw_gear_glyph(
    dc: &ID2D1DeviceContext,
    rc: RectF,
    ox: f32,
    oy: f32,
    s: f32,
    brush: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
) {
    let cx = ox + rc.center_x();
    let cy = oy + rc.center_y();
    let r_out = 5.2 * s;
    let r_in = 2.4 * s;
    unsafe {
        dc.DrawEllipse(
            &D2D1_ELLIPSE {
                point: v2(cx, cy),
                radiusX: r_in,
                radiusY: r_in,
            },
            brush,
            1.5 * s,
            None,
        );
        for i in 0..6 {
            let ang = i as f32 * std::f32::consts::PI / 3.0;
            let (sin, cos) = ang.sin_cos();
            dc.DrawLine(
                v2(cx + cos * (r_out - 1.2 * s), cy + sin * (r_out - 1.2 * s)),
                v2(cx + cos * (r_out + 1.4 * s), cy + sin * (r_out + 1.4 * s)),
                brush,
                1.8 * s,
                None,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_clock(
    dc: &ID2D1DeviceContext,
    dwrite: &IDWriteFactory,
    rc: RectF,
    time_text: &str,
    date_text: &str,
    vertical: bool,
    ox: f32,
    oy: f32,
    s: f32,
    ink: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
    muted: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
) -> Result<()> {
    let time_fmt = create_text_format(dwrite, if vertical { 11.5 * s } else { 12.5 * s }, true)?;
    let date_fmt = create_text_format(dwrite, if vertical { 9.5 * s } else { 10.5 * s }, false)?;
    let tw: Vec<u16> = time_text.encode_utf16().collect();
    let dw: Vec<u16> = date_text.encode_utf16().collect();

    let top_rect = D2D_RECT_F {
        left: ox + rc.x,
        top: oy + rc.y + 3.0 * s,
        right: ox + rc.right(),
        bottom: oy + rc.y + rc.h * 0.54,
    };
    let bot_rect = D2D_RECT_F {
        left: ox + rc.x,
        top: oy + rc.y + rc.h * 0.50,
        right: ox + rc.right(),
        bottom: oy + rc.bottom() - 2.0 * s,
    };
    unsafe {
        dc.DrawText(
            &tw,
            &time_fmt,
            &top_rect,
            ink,
            D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
            windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
        );
        dc.DrawText(
            &dw,
            &date_fmt,
            &bot_rect,
            muted,
            D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
            windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_section_divider(
    dc: &ID2D1DeviceContext,
    pill: RectF,
    ref_rect: RectF,
    after: bool,
    edge: DockEdge,
    ox: f32,
    oy: f32,
    s: f32,
    brush: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
) {
    let gap = 7.0 * s;
    let rect = if edge.is_vertical() {
        let y = if after {
            ref_rect.bottom() + gap
        } else {
            ref_rect.y - gap
        };
        D2D_RECT_F {
            left: ox + pill.x + 12.0 * s,
            top: oy + y - 0.5 * s,
            right: ox + pill.right() - 12.0 * s,
            bottom: oy + y + 0.5 * s,
        }
    } else {
        let x = if after {
            ref_rect.right() + gap
        } else {
            ref_rect.x - gap
        };
        D2D_RECT_F {
            left: ox + x - 0.5 * s,
            top: oy + pill.y + 12.0 * s,
            right: ox + x + 0.5 * s,
            bottom: oy + pill.bottom() - 12.0 * s,
        }
    };
    unsafe {
        dc.FillRectangle(&rect, brush);
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_hover_caption(
    dc: &ID2D1DeviceContext,
    dwrite: &IDWriteFactory,
    text: &str,
    anchor: RectF,
    edge: DockEdge,
    win_w: f32,
    win_h: f32,
    light_theme: bool,
    ox: f32,
    oy: f32,
    s: f32,
) -> Result<()> {
    let display: String = if text.chars().count() > 28 {
        format!("{}…", text.chars().take(27).collect::<String>())
    } else {
        text.to_string()
    };
    let wtext: Vec<u16> = display.encode_utf16().collect();
    let fmt = create_text_format(dwrite, 12.0 * s, true)?;
    let layout = unsafe { dwrite.CreateTextLayout(&wtext, &fmt, 260.0 * s, 32.0 * s)? };
    let mut metrics = DWRITE_TEXT_METRICS::default();
    unsafe { layout.GetMetrics(&mut metrics)? };

    let pad_x = 11.0 * s;
    let cap_w = (metrics.widthIncludingTrailingWhitespace + pad_x * 2.0).max(40.0 * s);
    let cap_h = 26.0 * s;
    let gap = 8.0 * s;

    let (mut cx, mut cy) = match edge {
        DockEdge::Bottom => (anchor.center_x() - cap_w * 0.5, anchor.y - gap - cap_h),
        DockEdge::Top => (anchor.center_x() - cap_w * 0.5, anchor.bottom() + gap),
        DockEdge::Left => (anchor.right() + gap, anchor.center_y() - cap_h * 0.5),
        DockEdge::Right => (anchor.x - gap - cap_w, anchor.center_y() - cap_h * 0.5),
    };
    cx = cx.clamp(4.0 * s, (win_w - cap_w - 4.0 * s).max(4.0 * s));
    cy = cy.clamp(4.0 * s, (win_h - cap_h - 4.0 * s).max(4.0 * s));

    let bg_col = if light_theme {
        d2d_rgba(0.97, 0.98, 1.0, 0.94)
    } else {
        d2d_rgba(0.11, 0.12, 0.15, 0.92)
    };
    let rim_col = if light_theme {
        d2d_rgba(0.0, 0.0, 0.0, 0.14)
    } else {
        d2d_rgba(1.0, 1.0, 1.0, 0.22)
    };
    let txt_col = if light_theme {
        d2d_rgba(0.07, 0.08, 0.10, 0.96)
    } else {
        d2d_rgba(0.97, 0.98, 1.0, 0.98)
    };

    unsafe {
        let bg = dc.CreateSolidColorBrush(&bg_col, None)?;
        let rim = dc.CreateSolidColorBrush(&rim_col, None)?;
        let txt = dc.CreateSolidColorBrush(&txt_col, None)?;
        let rr = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: ox + cx,
                top: oy + cy,
                right: ox + cx + cap_w,
                bottom: oy + cy + cap_h,
            },
            radiusX: cap_h * 0.5,
            radiusY: cap_h * 0.5,
        };
        dc.FillRoundedRectangle(&rr, &bg);
        dc.DrawRoundedRectangle(&rr, &rim, 1.0, None);
        dc.DrawText(
            &wtext,
            &fmt,
            &rr.rect,
            &txt,
            D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
            windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
        );
    }
    Ok(())
}

fn create_text_format(dwrite: &IDWriteFactory, size: f32, bold: bool) -> Result<IDWriteTextFormat> {
    let weight = if bold {
        DWRITE_FONT_WEIGHT_SEMI_BOLD
    } else {
        DWRITE_FONT_WEIGHT_MEDIUM
    };
    unsafe {
        let fmt = dwrite.CreateTextFormat(
            w!("Segoe UI Variable Text"),
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            w!(""),
        ).or_else(|_| {
            dwrite.CreateTextFormat(
                w!("Segoe UI"),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!(""),
            )
        })?;
        fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
        fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        Ok(fmt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WS_EX_NOREDIRECTIONBITMAP, WS_POPUP,
    };

    #[test]
    fn composition_liquid_glass_renders_all_four_edges_on_hidden_window() -> Result<()> {
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOREDIRECTIONBITMAP,
                w!("STATIC"),
                w!("macos-dock render test"),
                WS_POPUP,
                0,
                0,
                640,
                160,
                None,
                None,
                None,
                None,
            )?
        };
        struct Guard(HWND);
        impl Drop for Guard {
            fn drop(&mut self) {
                unsafe {
                    let _ = DestroyWindow(self.0);
                }
            }
        }
        let _guard = Guard(hwnd);

        let mut renderer = DockRenderer::new(hwnd, false, DockEdge::Bottom, 18.0, true)?;
        let status = SystemStatus::default();
        for edge in DockEdge::ALL {
            let (w, h) = if edge.is_vertical() { (160, 640) } else { (640, 160) };
            let frame = FrameDraw {
                width: w,
                height: h,
                scale: 1.0,
                edge,
                light_theme: edge == DockEdge::Top,
                corner_radius: 18.0,
                shimmer: true,
                visible: true,
                left_pill: Some(RectF::new(10.0, 90.0, 80.0, 56.0)),
                middle_pill: RectF::new(120.0, 80.0, 320.0, 66.0),
                right_pill: Some(RectF::new(470.0, 90.0, 160.0, 56.0)),
                start_btn: Some(RectF::new(16.0, 100.0, 32.0, 32.0)),
                search_btn: Some(RectF::new(52.0, 100.0, 32.0, 32.0)),
                slots: &[],
                items: &[],
                item_bitmaps: &[],
                dragging_slot: None,
                tray_icons: &[],
                tray_overflow_btn: Some(RectF::new(478.0, 106.0, 18.0, 22.0)),
                volume_btn: Some(RectF::new(500.0, 104.0, 26.0, 26.0)),
                network_btn: Some(RectF::new(528.0, 104.0, 24.0, 26.0)),
                clock_rect: Some(RectF::new(554.0, 98.0, 56.0, 38.0)),
                settings_btn: Some(RectF::new(612.0, 106.0, 22.0, 22.0)),
                status: &status,
                hovered: Some(HitTarget::StartButton),
                hover_caption: Some(("Start", RectF::new(16.0, 100.0, 32.0, 32.0))),
            };
            renderer.render(&frame)?;
        }
        Ok(())
    }
}

