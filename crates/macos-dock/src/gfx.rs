//! Native Windows 11 `Windows.UI.Composition` Liquid Glass + Per-Visual GPU Renderer.
//!
//! Architecture for locked 60/120 fps fisheye magnification even on 4K displays:
//! - Glass pills (`left`, `middle`, `right`): native `CreateHostBackdropBrush` + rounded clip
//!   + specular sheen + living shimmer + bevel/rim (`SetOffset`/`SetSize` only — zero redraws).
//! - App & Place icons: each icon is uploaded ONCE into a cached `128×128` `CompositionSurfaceBrush`
//!   and attached to a pooled GPU `SpriteVisual`. During magnification, only `SetOffset` and
//!   `SetSize` are updated on the Windows Compositor (<0.2 ms/frame, 0 pixels redrawn!).
//! - Running indicator dots & separators: native GPU `SpriteVisual`s with rounded clips.
//! - Left controls (Start/Search), Right controls (Tray/Volume/Network/Clock/Gear), and Hover
//!   Caption: tiny localized `CompositionDrawingSurface`s redrawn ONLY when their content changes.

use std::collections::HashMap;

use anyhow::{Context, Result};
use dock_core::geometry::{DockEdge, RectF};
use dock_core::model::{DockItem, IconSource};
use dock_win::icons::IconBitmap;
use dock_win::sysinfo::SystemStatus;
use dock_win::tray_host::TrayIconEntry;
use windows::Foundation::{Size, TimeSpan};
use windows::Graphics::DirectX::{DirectXAlphaMode, DirectXPixelFormat};
use windows::UI::Color;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{
    AnimationIterationBehavior, CompositionBitmapInterpolationMode, CompositionColorBrush,
    CompositionColorSpace, CompositionDrawingSurface, CompositionGraphicsDevice,
    CompositionLinearGradientBrush, CompositionRoundedRectangleGeometry, CompositionStretch,
    CompositionSurfaceBrush, Compositor, ContainerVisual, ShapeVisual, SpriteVisual,
    Vector2KeyFrameAnimation,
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
    DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_METRICS,
    DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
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

fn sheen_axis(edge: DockEdge) -> (Vector2, Vector2) {
    match edge {
        DockEdge::Bottom => (v2(0.0, 0.0), v2(0.0, 1.0)),
        DockEdge::Top => (v2(0.0, 1.0), v2(0.0, 0.0)),
        DockEdge::Left => (v2(1.0, 0.0), v2(0.0, 0.0)),
        DockEdge::Right => (v2(0.0, 0.0), v2(1.0, 0.0)),
    }
}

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

        let glass = compositor.CreateContainerVisual()?;
        glass.SetRelativeSizeAdjustment(v2(1.0, 1.0))?;
        let glass_clip = compositor.CreateRoundedRectangleGeometry()?;
        glass_clip.SetCornerRadius(v2(radius, radius))?;
        glass.SetClip(&compositor.CreateGeometricClipWithGeometry(&glass_clip)?)?;

        if let Ok(backdrop) = compositor.CreateHostBackdropBrush() {
            let bg_sprite = compositor.CreateSpriteVisual()?;
            bg_sprite.SetRelativeSizeAdjustment(v2(1.0, 1.0))?;
            bg_sprite.SetBrush(&backdrop)?;
            glass.Children()?.InsertAtTop(&bg_sprite)?;
        }

        let tint_color = if light_theme {
            rgba(246, 248, 252, 165)
        } else {
            rgba(22, 23, 28, 152)
        };
        let tint_sprite = compositor.CreateSpriteVisual()?;
        tint_sprite.SetRelativeSizeAdjustment(v2(1.0, 1.0))?;
        tint_sprite.SetBrush(&compositor.CreateColorBrushWithColor(tint_color)?)?;
        glass.Children()?.InsertAtTop(&tint_sprite)?;

        let sheen_sprite = new_sheen_sprite(compositor, light_theme, edge)?;
        glass.Children()?.InsertAtTop(&sheen_sprite)?;

        let (shimmer_brush, shimmer_start, shimmer_end) = if enable_shimmer {
            let (brush, anim_s, anim_e) = add_shimmer(compositor, &glass, light_theme, edge)?;
            (Some(brush), Some(anim_s), Some(anim_e))
        } else {
            (None, None, None)
        };

        root.Children()?.InsertAtTop(&glass)?;

        let (rim_visual, rim_geom, bevel_geom) = new_rim(compositor, light_theme, radius)?;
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

fn new_sheen_sprite(
    compositor: &Compositor,
    light_theme: bool,
    edge: DockEdge,
) -> Result<SpriteVisual> {
    let sheen = compositor.CreateLinearGradientBrush()?;
    let (s_start, s_end) = sheen_axis(edge);
    sheen.SetStartPoint(s_start)?;
    sheen.SetEndPoint(s_end)?;
    let sheen_alpha = if light_theme { 86 } else { 42 };
    let stops = sheen.ColorStops()?;
    stops.Append(
        &compositor
            .CreateColorGradientStopWithOffsetAndColor(0.0, rgba(255, 255, 255, sheen_alpha))?,
    )?;
    stops.Append(
        &compositor.CreateColorGradientStopWithOffsetAndColor(0.22, rgba(255, 255, 255, 0))?,
    )?;
    let sheen_sprite = compositor.CreateSpriteVisual()?;
    sheen_sprite.SetRelativeSizeAdjustment(v2(1.0, 1.0))?;
    sheen_sprite.SetBrush(&sheen)?;
    Ok(sheen_sprite)
}

fn add_shimmer(
    compositor: &Compositor,
    glass: &ContainerVisual,
    light_theme: bool,
    edge: DockEdge,
) -> Result<(
    CompositionLinearGradientBrush,
    Vector2KeyFrameAnimation,
    Vector2KeyFrameAnimation,
)> {
    let sweep_sprite = compositor.CreateSpriteVisual()?;
    sweep_sprite.SetRelativeSizeAdjustment(v2(1.0, 1.0))?;
    let brush = compositor.CreateLinearGradientBrush()?;
    let (s0, e0, s1, e1) = shimmer_sweep(edge);
    brush.SetStartPoint(s0)?;
    brush.SetEndPoint(e0)?;
    let peak = if light_theme { 34 } else { 20 };
    let st = brush.ColorStops()?;
    st.Append(&compositor.CreateColorGradientStopWithOffsetAndColor(0.0, rgba(255, 255, 255, 0))?)?;
    st.Append(
        &compositor.CreateColorGradientStopWithOffsetAndColor(0.38, rgba(255, 255, 255, 0))?,
    )?;
    st.Append(
        &compositor.CreateColorGradientStopWithOffsetAndColor(0.50, rgba(255, 255, 255, peak))?,
    )?;
    st.Append(
        &compositor.CreateColorGradientStopWithOffsetAndColor(0.62, rgba(255, 255, 255, 0))?,
    )?;
    st.Append(&compositor.CreateColorGradientStopWithOffsetAndColor(1.0, rgba(255, 255, 255, 0))?)?;
    sweep_sprite.SetBrush(&brush)?;
    glass.Children()?.InsertAtTop(&sweep_sprite)?;

    let anim_s = sweep_animation(compositor, s0, s1)?;
    let anim_e = sweep_animation(compositor, e0, e1)?;
    Ok((brush, anim_s, anim_e))
}

fn sweep_animation(
    compositor: &Compositor,
    from: Vector2,
    to: Vector2,
) -> Result<Vector2KeyFrameAnimation> {
    let dur = TimeSpan {
        Duration: 54_000_000,
    };
    let anim = compositor.CreateVector2KeyFrameAnimation()?;
    anim.InsertKeyFrame(0.0, from)?;
    anim.InsertKeyFrame(1.0, to)?;
    anim.SetDuration(dur)?;
    anim.SetIterationBehavior(AnimationIterationBehavior::Forever)?;
    Ok(anim)
}

fn new_rim_brush(
    compositor: &Compositor,
    light_theme: bool,
) -> Result<CompositionLinearGradientBrush> {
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
        rstops.Append(
            &compositor.CreateColorGradientStopWithOffsetAndColor(at, rgba(255, 255, 255, a))?,
        )?;
    }
    Ok(rim_brush)
}

fn new_rim(
    compositor: &Compositor,
    light_theme: bool,
    radius: f32,
) -> Result<(
    ShapeVisual,
    CompositionRoundedRectangleGeometry,
    CompositionRoundedRectangleGeometry,
)> {
    let stroke = 1.25_f32;
    let rim_brush = new_rim_brush(compositor, light_theme)?;

    let rim_geom = compositor.CreateRoundedRectangleGeometry()?;
    rim_geom.SetOffset(v2(stroke * 0.5, stroke * 0.5))?;
    rim_geom.SetCornerRadius(v2(
        (radius - stroke * 0.5).max(0.0),
        (radius - stroke * 0.5).max(0.0),
    ))?;
    let rim_shape = compositor.CreateSpriteShapeWithGeometry(&rim_geom)?;
    rim_shape.SetStrokeBrush(&rim_brush)?;
    rim_shape.SetStrokeThickness(stroke)?;

    let bevel_inset = stroke + 0.75;
    let bevel_geom = compositor.CreateRoundedRectangleGeometry()?;
    bevel_geom.SetOffset(v2(bevel_inset, bevel_inset))?;
    bevel_geom.SetCornerRadius(v2(
        (radius - bevel_inset).max(0.0),
        (radius - bevel_inset).max(0.0),
    ))?;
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
    Ok((rim_visual, rim_geom, bevel_geom))
}

/// Pooled GPU visual for one dock slot (icon sprite + running indicator dot).
struct SlotVisual {
    icon: SpriteVisual,
    dot: SpriteVisual,
    dot_clip: CompositionRoundedRectangleGeometry,
    bound_key: Option<String>,
    visible: bool,
    dot_visible: bool,
}

impl SlotVisual {
    fn new(compositor: &Compositor) -> Result<Self> {
        let icon = compositor.CreateSpriteVisual()?;
        icon.SetIsVisible(false)?;

        let dot = compositor.CreateSpriteVisual()?;
        let dot_clip = compositor.CreateRoundedRectangleGeometry()?;
        dot.SetClip(&compositor.CreateGeometricClipWithGeometry(&dot_clip)?)?;
        dot.SetIsVisible(false)?;

        Ok(Self {
            icon,
            dot,
            dot_clip,
            bound_key: None,
            visible: false,
            dot_visible: false,
        })
    }

    fn hide(&mut self) -> Result<()> {
        if self.visible {
            self.icon.SetIsVisible(false)?;
            self.visible = false;
        }
        if self.dot_visible {
            self.dot.SetIsVisible(false)?;
            self.dot_visible = false;
        }
        Ok(())
    }

    fn show_dot(&mut self, dr: RectF, brush: &CompositionColorBrush) -> Result<()> {
        self.dot.SetBrush(brush)?;
        self.dot.SetOffset(v3(dr.x, dr.y, 0.0))?;
        self.dot.SetSize(v2(dr.w, dr.h))?;
        let cr = dr.w.min(dr.h) * 0.5;
        self.dot_clip.SetSize(v2(dr.w, dr.h))?;
        self.dot_clip.SetCornerRadius(v2(cr, cr))?;
        if !self.dot_visible {
            self.dot.SetIsVisible(true)?;
            self.dot_visible = true;
        }
        Ok(())
    }
}

/// Cache key for localized left/right panel redraws so we NEVER redraw during icon magnification!
#[derive(Clone, PartialEq)]
struct LeftCacheKey {
    w: u32,
    h: u32,
    light: bool,
    vert: bool,
    hovered_start: bool,
    hovered_search: bool,
}

#[derive(Clone, PartialEq)]
struct RightCacheKey {
    w: u32,
    h: u32,
    light: bool,
    edge: DockEdge,
    tray_gen: u64,
    tray_count: usize,
    has_overflow: bool,
    status: SystemStatus,
    hovered: Option<HitTarget>,
    show_tray_clock: bool,
}

#[derive(Clone, PartialEq)]
struct CaptionCacheKey {
    text: String,
    light: bool,
    scale_pct: u32,
}

/// Everything needed to update the GPU compositor tree in one frame.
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
    pub left_box: Option<RectF>,
    pub right_box: Option<RectF>,
    pub start_btn: Option<RectF>,
    pub search_btn: Option<RectF>,
    pub slots: &'a [RenderedSlot],
    pub items: &'a [DockItem],
    pub item_keys: &'a [IconSource],
    pub item_bitmaps: &'a [Option<&'a IconBitmap>],
    pub dragging_slot: Option<(usize, f32, f32)>,
    pub tray_gen: u64,
    pub tray_icons: &'a [(RectF, &'a TrayIconEntry)],
    pub tray_overflow_btn: Option<RectF>,
    pub volume_btn: Option<RectF>,
    pub network_btn: Option<RectF>,
    pub clock_rect: Option<RectF>,
    pub settings_btn: Option<RectF>,
    pub show_tray_clock: bool,
    pub status: &'a SystemStatus,
    pub hovered: Option<HitTarget>,
    pub hover_caption: Option<(&'a str, RectF)>,
}

/// Complete WinRT Composition + Hardware Direct2D/DirectWrite GPU rendering engine.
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

    // Localized panel sprites (redrawn ONLY when content/status/hover changes)
    left_visual: SpriteVisual,
    left_surface: Option<CompositionDrawingSurface>,
    left_key: Option<LeftCacheKey>,

    right_visual: SpriteVisual,
    right_surface: Option<CompositionDrawingSurface>,
    right_key: Option<RightCacheKey>,

    // Unified-mode thin section dividers (native color sprites)
    div_left: SpriteVisual,
    div_right: SpriteVisual,

    // Pooled per-slot GPU visuals (icons + running indicator dots)
    slots_layer: ContainerVisual,
    slot_pool: Vec<SlotVisual>,
    icon_brushes: HashMap<String, (CompositionDrawingSurface, CompositionSurfaceBrush)>,

    // Shared solid color brushes for dots & dividers
    dot_active_dark: CompositionColorBrush,
    dot_active_light: CompositionColorBrush,
    dot_run_dark: CompositionColorBrush,
    dot_run_light: CompositionColorBrush,
    div_dark: CompositionColorBrush,
    div_light: CompositionColorBrush,

    // Floating hover caption sprite (redrawn only when label text changes)
    caption_visual: SpriteVisual,
    caption_surface: Option<CompositionDrawingSurface>,
    caption_key: Option<CaptionCacheKey>,
    caption_size: (f32, f32),
    caption_rect: Option<RectF>,

    built_light_theme: bool,
    built_edge: DockEdge,
    built_shimmer: bool,
    hwnd: HWND,
}

impl DockRenderer {
    pub fn new(
        hwnd: HWND,
        light_theme: bool,
        edge: DockEdge,
        radius: f32,
        shimmer: bool,
    ) -> Result<Self> {
        // SAFETY: `hwnd` is the window that the caller created for this renderer. `enable` is the
        // `BOOL` that `DWMWA_USE_HOSTBACKDROPBRUSH` requires, and it is passed with its size.
        unsafe {
            let enable = BOOL::from(true);
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_HOSTBACKDROPBRUSH,
                (&raw const enable).cast(),
                size_of_val(&enable) as u32,
            );
        }

        // SAFETY: The options structure is passed by value with its true `dwSize`. `_dispatcher`
        // keeps the returned controller alive as long as the renderer.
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
        // SAFETY: `hwnd` is the window that the caller created for this renderer, and it is passed
        // by value. `_target` keeps the returned target alive as long as the renderer.
        let target = unsafe { desktop_interop.CreateDesktopWindowTarget(hwnd, true)? };

        let d3d = create_d3d11_device()?;
        let dxgi: IDXGIDevice = d3d.cast()?;
        // SAFETY: `dxgi` is a live interface of the Direct3D device created above, which has the
        // BGRA support that Direct2D needs. The `None` properties are optional.
        let d2d = unsafe { D2D1CreateDevice(&dxgi, None)? };
        let comp_interop: ICompositorInterop = compositor.cast()?;
        // SAFETY: `d2d` is a live Direct2D device, which is a type of rendering device that this
        // call accepts. `graphics` holds its own reference.
        let graphics = unsafe { comp_interop.CreateGraphicsDevice(&d2d)? };
        // SAFETY: The type of `dwrite` selects the IID, so the returned pointer has the type of its
        // wrapper.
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

        let div_dark = compositor.CreateColorBrushWithColor(rgba(255, 255, 255, 52))?;
        let div_light = compositor.CreateColorBrushWithColor(rgba(0, 0, 0, 44))?;
        let dot_active_dark = compositor.CreateColorBrushWithColor(rgba(115, 200, 255, 250))?;
        let dot_active_light = compositor.CreateColorBrushWithColor(rgba(25, 115, 242, 245))?;
        let dot_run_dark = compositor.CreateColorBrushWithColor(rgba(242, 246, 255, 205))?;
        let dot_run_light = compositor.CreateColorBrushWithColor(rgba(38, 45, 56, 185))?;

        let div_left = compositor.CreateSpriteVisual()?;
        div_left.SetIsVisible(false)?;
        let div_right = compositor.CreateSpriteVisual()?;
        div_right.SetIsVisible(false)?;
        root.Children()?.InsertAtTop(&div_left)?;
        root.Children()?.InsertAtTop(&div_right)?;

        let left_visual = compositor.CreateSpriteVisual()?;
        left_visual.SetIsVisible(false)?;
        root.Children()?.InsertAtTop(&left_visual)?;

        let right_visual = compositor.CreateSpriteVisual()?;
        right_visual.SetIsVisible(false)?;
        root.Children()?.InsertAtTop(&right_visual)?;

        let slots_layer = compositor.CreateContainerVisual()?;
        slots_layer.SetRelativeSizeAdjustment(v2(1.0, 1.0))?;
        root.Children()?.InsertAtTop(&slots_layer)?;

        let caption_visual = compositor.CreateSpriteVisual()?;
        caption_visual.SetIsVisible(false)?;
        root.Children()?.InsertAtTop(&caption_visual)?;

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
            left_visual,
            left_surface: None,
            left_key: None,
            right_visual,
            right_surface: None,
            right_key: None,
            div_left,
            div_right,
            slots_layer,
            slot_pool: Vec::new(),
            icon_brushes: HashMap::new(),
            dot_active_dark,
            dot_active_light,
            dot_run_dark,
            dot_run_light,
            div_dark,
            div_light,
            caption_visual,
            caption_surface: None,
            caption_key: None,
            caption_size: (0.0, 0.0),
            caption_rect: None,
            built_light_theme: light_theme,
            built_edge: edge,
            built_shimmer: shimmer,
            hwnd,
        })
    }

    pub fn clear_icon_brushes(&mut self) {
        self.icon_brushes.clear();
        for sv in &mut self.slot_pool {
            sv.bound_key = None;
        }
    }

    /// Returns the window-local bounds of the currently visible hover caption (if any).
    pub fn caption_bounds(&self) -> Option<RectF> {
        self.caption_rect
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

        // SAFETY: `self.hwnd` is the window that the caller created for this renderer. `enable` is
        // the `BOOL` that `DWMWA_USE_HOSTBACKDROPBRUSH` requires, and it is passed with its size.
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

    fn get_or_create_icon_brush(
        &mut self,
        cache_key: &str,
        bmp: Option<&IconBitmap>,
        label: &str,
    ) -> Result<CompositionSurfaceBrush> {
        if let Some((_, brush)) = self.icon_brushes.get(cache_key) {
            return Ok(brush.clone());
        }

        // Upload icon ONCE into a crisp 128×128 GPU CompositionDrawingSurface!
        let side = 128u32;
        let surface = self.graphics.CreateDrawingSurface(
            Size {
                Width: side as f32,
                Height: side as f32,
            },
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            DirectXAlphaMode::Premultiplied,
        )?;
        let interop: ICompositionDrawingSurfaceInterop = surface.cast()?;
        let mut offset = POINT::default();
        // SAFETY: `graphics` is made from a Direct2D device, so `BeginDraw` can return an
        // `ID2D1DeviceContext`. `offset` is a live local. The closure catches each drawing error,
        // so `EndDraw` always follows `BeginDraw`.
        unsafe {
            let dc: ID2D1DeviceContext = interop.BeginDraw(None, &mut offset)?;
            dc.SetDpi(96.0, 96.0);
            dc.SetTransform(&Matrix3x2::translation(offset.x as f32, offset.y as f32));
            dc.Clear(Some(&d2d_rgba(0.0, 0.0, 0.0, 0.0)));

            let res = (|| -> Result<()> {
                let s = side as f32;
                let shadow_brush =
                    dc.CreateSolidColorBrush(&d2d_rgba(0.0, 0.0, 0.0, 0.24), None)?;
                dc.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: v2(s * 0.5, s * 0.94),
                        radiusX: s * 0.34,
                        radiusY: s * 0.045,
                    },
                    &shadow_brush,
                );
                if let Some(b) = bmp {
                    let dest = D2D_RECT_F {
                        left: 4.0,
                        top: 2.0,
                        right: s - 4.0,
                        bottom: s - 6.0,
                    };
                    draw_bitmap(&dc, b, dest, 1.0)?;
                } else {
                    let tile_bg =
                        dc.CreateSolidColorBrush(&d2d_rgba(0.24, 0.45, 0.88, 0.94), None)?;
                    let ink = dc.CreateSolidColorBrush(&d2d_rgba(1.0, 1.0, 1.0, 0.96), None)?;
                    let rr = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: 8.0,
                            top: 6.0,
                            right: s - 8.0,
                            bottom: s - 10.0,
                        },
                        radiusX: 26.0,
                        radiusY: 26.0,
                    };
                    dc.FillRoundedRectangle(&rr, &tile_bg);
                    let ch: String = label.chars().next().unwrap_or('A').to_uppercase().collect();
                    let wtext: Vec<u16> = ch.encode_utf16().collect();
                    let fmt = create_text_format(&self.dwrite, 54.0, true)?;
                    dc.DrawText(
                        &wtext,
                        &fmt,
                        &rr.rect,
                        &ink,
                        D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                        DWRITE_MEASURING_MODE_NATURAL,
                    );
                }
                Ok(())
            })();
            let end_r = interop.EndDraw();
            res?;
            end_r?;
        }

        let brush = self.compositor.CreateSurfaceBrushWithSurface(&surface)?;
        brush.SetStretch(CompositionStretch::Fill)?;
        brush.SetBitmapInterpolationMode(CompositionBitmapInterpolationMode::Linear)?;
        self.icon_brushes
            .insert(cache_key.to_string(), (surface, brush.clone()));
        Ok(brush)
    }

    fn update_left_panel(&mut self, f: &FrameDraw<'_>) -> Result<()> {
        let Some(lb) = f.left_box else {
            self.left_visual.SetIsVisible(false)?;
            return Ok(());
        };
        let w = lb.w.ceil().max(1.0) as u32;
        let h = lb.h.ceil().max(1.0) as u32;
        self.left_visual.SetIsVisible(true)?;
        self.left_visual.SetOffset(v3(lb.x, lb.y, 0.0))?;
        self.left_visual.SetSize(v2(w as f32, h as f32))?;

        let key = LeftCacheKey {
            w,
            h,
            light: f.light_theme,
            vert: f.edge.is_vertical(),
            hovered_start: f.hovered == Some(HitTarget::StartButton),
            hovered_search: f.hovered == Some(HitTarget::SearchButton),
        };
        if self.left_key.as_ref() == Some(&key) {
            return Ok(());
        }

        let surface = self.graphics.CreateDrawingSurface(
            Size {
                Width: w as f32,
                Height: h as f32,
            },
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            DirectXAlphaMode::Premultiplied,
        )?;
        let interop: ICompositionDrawingSurfaceInterop = surface.cast()?;
        let mut offset = POINT::default();
        let s = f.scale;
        let ink = if f.light_theme {
            d2d_rgba(0.07, 0.08, 0.10, 0.92)
        } else {
            d2d_rgba(0.96, 0.97, 0.99, 0.94)
        };
        let hover_fill = if f.light_theme {
            d2d_rgba(0.0, 0.0, 0.0, 0.10)
        } else {
            d2d_rgba(1.0, 1.0, 1.0, 0.16)
        };
        // SAFETY: `graphics` is made from a Direct2D device, so `BeginDraw` can return an
        // `ID2D1DeviceContext`. `offset` is a live local. The closure catches the brush errors, so
        // `EndDraw` always follows, and the glyph helpers draw only before it.
        unsafe {
            let dc: ID2D1DeviceContext = interop.BeginDraw(None, &mut offset)?;
            dc.SetDpi(96.0, 96.0);
            dc.SetTransform(&Matrix3x2::translation(offset.x as f32, offset.y as f32));
            dc.Clear(Some(&d2d_rgba(0.0, 0.0, 0.0, 0.0)));
            let res = (|| -> Result<()> {
                let ink_b = dc.CreateSolidColorBrush(&ink, None)?;
                let hov_b = dc.CreateSolidColorBrush(&hover_fill, None)?;
                if let Some(rc) = f.start_btn {
                    let loc = RectF::new(rc.x - lb.x, rc.y - lb.y, rc.w, rc.h);
                    if key.hovered_start {
                        draw_round_rect(&dc, loc, 9.0 * s, &hov_b);
                    }
                    draw_windows_logo(&dc, loc, s, &ink_b);
                }
                if let Some(rc) = f.search_btn {
                    let loc = RectF::new(rc.x - lb.x, rc.y - lb.y, rc.w, rc.h);
                    if key.hovered_search {
                        draw_round_rect(&dc, loc, 9.0 * s, &hov_b);
                    }
                    draw_search_glyph(&dc, loc, s, &ink_b);
                }
                Ok(())
            })();
            let end_r = interop.EndDraw();
            res?;
            end_r?;
        }

        let brush = self.compositor.CreateSurfaceBrushWithSurface(&surface)?;
        brush.SetStretch(CompositionStretch::None)?;
        self.left_visual.SetBrush(&brush)?;
        self.left_surface = Some(surface);
        self.left_key = Some(key);
        Ok(())
    }

    fn update_right_panel(&mut self, f: &FrameDraw<'_>) -> Result<()> {
        let Some(rb) = f.right_box else {
            self.right_visual.SetIsVisible(false)?;
            return Ok(());
        };
        let w = rb.w.ceil().max(1.0) as u32;
        let h = rb.h.ceil().max(1.0) as u32;
        self.right_visual.SetIsVisible(true)?;
        self.right_visual.SetOffset(v3(rb.x, rb.y, 0.0))?;
        self.right_visual.SetSize(v2(w as f32, h as f32))?;

        let right_hover = match f.hovered {
            Some(
                t @ (HitTarget::TrayIcon(_)
                | HitTarget::TrayOverflow
                | HitTarget::Volume
                | HitTarget::Network
                | HitTarget::Clock
                | HitTarget::Settings),
            ) => Some(t),
            _ => None,
        };
        let key = RightCacheKey {
            w,
            h,
            light: f.light_theme,
            edge: f.edge,
            tray_gen: f.tray_gen,
            tray_count: f.tray_icons.len(),
            has_overflow: f.tray_overflow_btn.is_some(),
            status: f.status.clone(),
            hovered: right_hover,
            show_tray_clock: f.show_tray_clock,
        };
        if self.right_key.as_ref() == Some(&key) {
            return Ok(());
        }

        let surface = self.graphics.CreateDrawingSurface(
            Size {
                Width: w as f32,
                Height: h as f32,
            },
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            DirectXAlphaMode::Premultiplied,
        )?;
        let interop: ICompositionDrawingSurfaceInterop = surface.cast()?;
        let mut offset = POINT::default();

        // SAFETY: `graphics` is made from a Direct2D device, so `BeginDraw` can return an
        // `ID2D1DeviceContext`. `offset` is a live local. `draw_right_controls` returns its errors
        // as a value, so `EndDraw` always follows `BeginDraw`.
        unsafe {
            let dc: ID2D1DeviceContext = interop.BeginDraw(None, &mut offset)?;
            dc.SetDpi(96.0, 96.0);
            dc.SetTransform(&Matrix3x2::translation(offset.x as f32, offset.y as f32));
            dc.Clear(Some(&d2d_rgba(0.0, 0.0, 0.0, 0.0)));
            let res = draw_right_controls(&dc, &self.dwrite, f, rb, right_hover);
            let end_r = interop.EndDraw();
            res?;
            end_r?;
        }

        let brush = self.compositor.CreateSurfaceBrushWithSurface(&surface)?;
        brush.SetStretch(CompositionStretch::None)?;
        self.right_visual.SetBrush(&brush)?;
        self.right_surface = Some(surface);
        self.right_key = Some(key);
        Ok(())
    }

    fn update_caption(&mut self, f: &FrameDraw<'_>) -> Result<()> {
        let Some((text, anchor)) = f.hover_caption.filter(|(t, _)| !t.is_empty()) else {
            self.caption_visual.SetIsVisible(false)?;
            self.caption_rect = None;
            return Ok(());
        };
        let s = f.scale;
        let display: String = if text.chars().count() > 28 {
            format!("{}…", text.chars().take(27).collect::<String>())
        } else {
            text.to_string()
        };
        let key = CaptionCacheKey {
            text: display,
            light: f.light_theme,
            scale_pct: (s * 100.0).round() as u32,
        };

        if self.caption_key.as_ref() != Some(&key) {
            self.redraw_caption(f, key)?;
        }

        let (cap_w, cap_h) = self.caption_size;
        let gap = 7.0 * s;
        let win_w = f.width as f32;
        let win_h = f.height as f32;
        let (mut cx, mut cy) = match f.edge {
            DockEdge::Bottom => (anchor.center_x() - cap_w * 0.5, anchor.y - gap - cap_h),
            DockEdge::Top => (anchor.center_x() - cap_w * 0.5, anchor.bottom() + gap),
            DockEdge::Left => (anchor.right() + gap, anchor.center_y() - cap_h * 0.5),
            DockEdge::Right => (anchor.x - gap - cap_w, anchor.center_y() - cap_h * 0.5),
        };
        cx = cx.clamp(4.0 * s, (win_w - cap_w - 4.0 * s).max(4.0 * s));
        cy = cy.clamp(4.0 * s, (win_h - cap_h - 4.0 * s).max(4.0 * s));

        self.caption_visual.SetOffset(v3(cx, cy, 0.0))?;
        self.caption_visual.SetIsVisible(true)?;
        self.caption_rect = Some(RectF::new(cx, cy, cap_w, cap_h));
        Ok(())
    }

    fn redraw_caption(&mut self, f: &FrameDraw<'_>, key: CaptionCacheKey) -> Result<()> {
        let s = f.scale;
        let wtext: Vec<u16> = key.text.encode_utf16().collect();
        let fmt = create_text_format(&self.dwrite, 12.0 * s, true)?;
        // SAFETY: `wtext` is passed as a slice with its length, and the layout copies the text.
        // `fmt` is a live format object.
        let layout = unsafe {
            self.dwrite
                .CreateTextLayout(&wtext, &fmt, 260.0 * s, 32.0 * s)?
        };
        let mut metrics = DWRITE_TEXT_METRICS::default();
        // SAFETY: `metrics` is a live local of the structure type that `GetMetrics` fills.
        unsafe { layout.GetMetrics(&mut metrics)? };

        let pad_x = 12.0 * s;
        let cap_w = (metrics.widthIncludingTrailingWhitespace + pad_x * 2.0)
            .max(44.0 * s)
            .ceil();
        let cap_h = (26.0 * s).ceil();

        let surface = self.graphics.CreateDrawingSurface(
            Size {
                Width: cap_w,
                Height: cap_h,
            },
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            DirectXAlphaMode::Premultiplied,
        )?;
        let interop: ICompositionDrawingSurfaceInterop = surface.cast()?;
        let mut offset = POINT::default();

        // SAFETY: `graphics` is made from a Direct2D device, so `BeginDraw` can return an
        // `ID2D1DeviceContext`. `offset` is a live local. `draw_caption_pill` returns its errors as
        // a value, so `EndDraw` always follows `BeginDraw`.
        unsafe {
            let dc: ID2D1DeviceContext = interop.BeginDraw(None, &mut offset)?;
            dc.SetDpi(96.0, 96.0);
            dc.SetTransform(&Matrix3x2::translation(offset.x as f32, offset.y as f32));
            dc.Clear(Some(&d2d_rgba(0.0, 0.0, 0.0, 0.0)));
            let res = draw_caption_pill(&dc, f.light_theme, &wtext, &fmt, (cap_w, cap_h));
            let end_r = interop.EndDraw();
            res?;
            end_r?;
        }

        let brush = self.compositor.CreateSurfaceBrushWithSurface(&surface)?;
        brush.SetStretch(CompositionStretch::None)?;
        self.caption_visual.SetBrush(&brush)?;
        self.caption_visual.SetSize(v2(cap_w, cap_h))?;
        self.caption_surface = Some(surface);
        self.caption_size = (cap_w, cap_h);
        self.caption_key = Some(key);
        Ok(())
    }

    fn update_section_dividers(&self, f: &FrameDraw<'_>) -> Result<()> {
        let s = f.scale;
        let div_brush = if f.light_theme {
            &self.div_light
        } else {
            &self.div_dark
        };
        if f.left_pill.is_none() {
            if let Some(lb) = f.left_box {
                let r = section_divider_rect(f.middle_pill, lb, true, f.edge, s);
                self.div_left.SetBrush(div_brush)?;
                self.div_left.SetOffset(v3(r.x, r.y, 0.0))?;
                self.div_left.SetSize(v2(r.w, r.h))?;
                self.div_left.SetIsVisible(true)?;
            } else {
                self.div_left.SetIsVisible(false)?;
            }
            if let Some(rb) = f.right_box {
                let r = section_divider_rect(f.middle_pill, rb, false, f.edge, s);
                self.div_right.SetBrush(div_brush)?;
                self.div_right.SetOffset(v3(r.x, r.y, 0.0))?;
                self.div_right.SetSize(v2(r.w, r.h))?;
                self.div_right.SetIsVisible(true)?;
            } else {
                self.div_right.SetIsVisible(false)?;
            }
        } else {
            self.div_left.SetIsVisible(false)?;
            self.div_right.SetIsVisible(false)?;
        }
        Ok(())
    }

    fn update_separator_slot(
        &mut self,
        f: &FrameDraw<'_>,
        idx: usize,
        r: RectF,
        sep_brush: &CompositionColorBrush,
    ) -> Result<()> {
        let s = f.scale;
        let sr = if f.edge.is_vertical() {
            RectF::new(
                r.x + r.w * 0.16,
                r.center_y() - 0.75 * s,
                (r.w * 0.68).max(2.0),
                1.5 * s,
            )
        } else {
            RectF::new(
                r.center_x() - 0.75 * s,
                r.y + r.h * 0.16,
                1.5 * s,
                (r.h * 0.68).max(2.0),
            )
        };
        let sv = &mut self.slot_pool[idx];
        if sv.bound_key.as_deref() != Some("__sep__") {
            sv.icon.SetBrush(sep_brush)?;
            sv.bound_key = Some("__sep__".into());
        }
        sv.icon.SetOffset(v3(sr.x, sr.y, 0.0))?;
        sv.icon.SetSize(v2(sr.w, sr.h))?;
        sv.icon.SetOpacity(1.0)?;
        if !sv.visible {
            sv.icon.SetIsVisible(true)?;
            sv.visible = true;
        }
        if sv.dot_visible {
            sv.dot.SetIsVisible(false)?;
            sv.dot_visible = false;
        }
        Ok(())
    }

    fn update_icon_slot(
        &mut self,
        f: &FrameDraw<'_>,
        idx: usize,
        r: RectF,
        is_dragged: bool,
        dot_active: &CompositionColorBrush,
        dot_run: &CompositionColorBrush,
    ) -> Result<()> {
        let s = f.scale;
        let item = &f.items[idx];
        let key_str = format!("{:?}|{}", f.item_keys[idx], item.label());
        let needs_brush = self.slot_pool[idx].bound_key.as_deref() != Some(&key_str);
        if needs_brush {
            let bmp = f.item_bitmaps.get(idx).and_then(|o| *o);
            let brush = self.get_or_create_icon_brush(&key_str, bmp, item.label())?;
            let sv = &mut self.slot_pool[idx];
            sv.icon.SetBrush(&brush)?;
            sv.bound_key = Some(key_str);
        }
        let sv = &mut self.slot_pool[idx];
        sv.icon.SetOffset(v3(r.x, r.y, 0.0))?;
        sv.icon.SetSize(v2(r.w.max(1.0), r.h.max(1.0)))?;
        sv.icon.SetOpacity(if is_dragged { 0.85 } else { 1.0 })?;
        if !sv.visible {
            sv.icon.SetIsVisible(true)?;
            sv.visible = true;
        }

        // Running app indicator dot
        if let DockItem::App(app) = item
            && app.is_running()
            && !is_dragged
        {
            let dr = running_dot_rect(r, f.middle_pill, f.edge, app.is_foreground, s);
            sv.show_dot(
                dr,
                if app.is_foreground {
                    dot_active
                } else {
                    dot_run
                },
            )?;
        } else if sv.dot_visible {
            sv.dot.SetIsVisible(false)?;
            sv.dot_visible = false;
        }
        Ok(())
    }

    /// Updates the entire GPU compositor visual tree in < 0.2 ms (zero pixel redraws while magnifying!).
    pub fn render(&mut self, f: &FrameDraw<'_>) -> Result<()> {
        let s = f.scale;
        let rad_px = f.corner_radius * s;
        self.rebuild_glass_if_needed(f.light_theme, f.edge, rad_px, f.shimmer)?;

        // 1. Update glass pills (pure GPU transform/clip updates).
        self.left_glass
            .update(f.left_pill, rad_px, f.visible && f.shimmer)?;
        self.middle_glass
            .update(Some(f.middle_pill), rad_px, f.visible && f.shimmer)?;
        self.right_glass
            .update(f.right_pill, rad_px, f.visible && f.shimmer)?;

        // 2. Update unified section dividers.
        self.update_section_dividers(f)?;

        // 3. Update localized Left & Right panels (only redraws if state/hover/clock changed!).
        self.update_left_panel(f)?;
        self.update_right_panel(f)?;

        // 4. Grow slot visual pool if needed.
        let count = f.slots.len().min(f.items.len());
        while self.slot_pool.len() < count {
            let sv = SlotVisual::new(&self.compositor)?;
            self.slots_layer.Children()?.InsertAtTop(&sv.dot)?;
            self.slots_layer.Children()?.InsertAtTop(&sv.icon)?;
            self.slot_pool.push(sv);
        }

        // 5. Update every icon & separator SpriteVisual via pure GPU SetOffset/SetSize!
        let dot_active = if f.light_theme {
            self.dot_active_light.clone()
        } else {
            self.dot_active_dark.clone()
        };
        let dot_run = if f.light_theme {
            self.dot_run_light.clone()
        } else {
            self.dot_run_dark.clone()
        };
        let sep_brush = if f.light_theme {
            self.div_light.clone()
        } else {
            self.div_dark.clone()
        };

        for idx in 0..count {
            let item = &f.items[idx];
            let slot = &f.slots[idx];
            let r = if let Some((di, dx, dy)) = f.dragging_slot
                && di == idx
            {
                RectF::new(
                    dx - slot.rect.w * 0.5,
                    dy - slot.rect.h * 0.5,
                    slot.rect.w,
                    slot.rect.h,
                )
            } else {
                slot.rect
            };
            let is_dragged = f.dragging_slot.is_some_and(|(di, _, _)| di == idx);

            match item {
                DockItem::Separator => self.update_separator_slot(f, idx, r, &sep_brush)?,
                DockItem::App(_) | DockItem::Place(_) => {
                    self.update_icon_slot(f, idx, r, is_dragged, &dot_active, &dot_run)?;
                }
            }
        }

        // Hide unused pooled slots.
        for sv in self.slot_pool.iter_mut().skip(count) {
            sv.hide()?;
        }

        // 6. Update floating hover caption.
        self.update_caption(f)?;
        Ok(())
    }
}

fn section_divider_rect(
    pill: RectF,
    section_box: RectF,
    after: bool,
    edge: DockEdge,
    s: f32,
) -> RectF {
    let gap = 7.0 * s;
    if edge.is_vertical() {
        let y = if after {
            section_box.bottom() + gap
        } else {
            section_box.y - gap
        };
        RectF::new(
            pill.x + 12.0 * s,
            y - 0.5 * s,
            (pill.w - 24.0 * s).max(2.0),
            1.0 * s,
        )
    } else {
        let x = if after {
            section_box.right() + gap
        } else {
            section_box.x - gap
        };
        RectF::new(
            x - 0.5 * s,
            pill.y + 12.0 * s,
            1.0 * s,
            (pill.h - 24.0 * s).max(2.0),
        )
    }
}

fn running_dot_rect(icon_rc: RectF, pill_rc: RectF, edge: DockEdge, active: bool, s: f32) -> RectF {
    let dot_len = if active { 14.0 * s } else { 4.5 * s };
    let dot_thick = 3.0 * s;
    let margin = 2.5 * s;
    match edge {
        DockEdge::Bottom => RectF::new(
            icon_rc.center_x() - dot_len * 0.5,
            pill_rc.bottom() - margin - dot_thick,
            dot_len,
            dot_thick,
        ),
        DockEdge::Top => RectF::new(
            icon_rc.center_x() - dot_len * 0.5,
            pill_rc.y + margin,
            dot_len,
            dot_thick,
        ),
        DockEdge::Left => RectF::new(
            pill_rc.x + margin,
            icon_rc.center_y() - dot_len * 0.5,
            dot_thick,
            dot_len,
        ),
        DockEdge::Right => RectF::new(
            pill_rc.right() - margin - dot_thick,
            icon_rc.center_y() - dot_len * 0.5,
            dot_thick,
            dot_len,
        ),
    }
}

fn create_d3d11_device() -> Result<ID3D11Device> {
    let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
    // Prefer Hardware GPU for instant icon/panel surface uploads, fallback to WARP if unavailable.
    for driver in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
        let mut device = None;
        // SAFETY: `device` is a live local for the one result that is requested. The null software
        // module is correct, because neither driver type is the software type.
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

fn draw_right_controls(
    dc: &ID2D1DeviceContext,
    dwrite: &IDWriteFactory,
    f: &FrameDraw<'_>,
    rb: RectF,
    right_hover: Option<HitTarget>,
) -> Result<()> {
    let s = f.scale;
    let [ink_b, muted_b, hov_b] = right_panel_brushes(dc, f.light_theme)?;
    draw_tray_icons(dc, f.tray_icons, rb, right_hover, s, &hov_b)?;
    // SAFETY: `update_right_panel` calls this between `BeginDraw` and `EndDraw` of `dc`, as the
    // glyph helpers require. All brushes come from the same `dc`.
    unsafe {
        if let Some(rc) = f.tray_overflow_btn {
            let loc = RectF::new(rc.x - rb.x, rc.y - rb.y, rc.w, rc.h);
            if right_hover == Some(HitTarget::TrayOverflow) {
                draw_round_rect(dc, loc, 6.0 * s, &hov_b);
            }
            draw_chevron_glyph(dc, loc, f.edge, s, &ink_b);
        }
        if let Some(rc) = f.volume_btn {
            let loc = RectF::new(rc.x - rb.x, rc.y - rb.y, rc.w, rc.h);
            if right_hover == Some(HitTarget::Volume) {
                draw_round_rect(dc, loc, 7.0 * s, &hov_b);
            }
            draw_volume_glyph(dc, loc, f.status.volume_percent, f.status.muted, s, &ink_b);
        }
        if let Some(rc) = f.network_btn {
            let loc = RectF::new(rc.x - rb.x, rc.y - rb.y, rc.w, rc.h);
            if right_hover == Some(HitTarget::Network) {
                draw_round_rect(dc, loc, 7.0 * s, &hov_b);
            }
            draw_network_glyph(dc, loc, f.status.online, s, &ink_b, &muted_b);
        }
        if let Some(rc) = f.clock_rect {
            let loc = RectF::new(rc.x - rb.x, rc.y - rb.y, rc.w, rc.h);
            if right_hover == Some(HitTarget::Clock) {
                draw_round_rect(dc, loc, 8.0 * s, &hov_b);
            }
            draw_clock(
                dc,
                dwrite,
                loc,
                &f.status.time_text,
                &f.status.date_text,
                f.edge.is_vertical(),
                s,
                &ink_b,
                &muted_b,
            )?;
        }
        if let Some(rc) = f.settings_btn {
            let loc = RectF::new(rc.x - rb.x, rc.y - rb.y, rc.w, rc.h);
            if right_hover == Some(HitTarget::Settings) {
                draw_round_rect(dc, loc, 7.0 * s, &hov_b);
            }
            draw_gear_glyph(dc, loc, s, &muted_b);
        }
    }
    Ok(())
}

fn right_panel_brushes(
    dc: &ID2D1DeviceContext,
    light_theme: bool,
) -> Result<[windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush; 3]> {
    let ink = if light_theme {
        d2d_rgba(0.07, 0.08, 0.10, 0.92)
    } else {
        d2d_rgba(0.96, 0.97, 0.99, 0.94)
    };
    let ink_muted = if light_theme {
        d2d_rgba(0.12, 0.14, 0.18, 0.62)
    } else {
        d2d_rgba(0.85, 0.88, 0.94, 0.66)
    };
    let hover_fill = if light_theme {
        d2d_rgba(0.0, 0.0, 0.0, 0.10)
    } else {
        d2d_rgba(1.0, 1.0, 1.0, 0.16)
    };
    // SAFETY: The three colors are live locals, and Direct2D copies each color into its new brush.
    unsafe {
        let ink_b = dc.CreateSolidColorBrush(&ink, None)?;
        let muted_b = dc.CreateSolidColorBrush(&ink_muted, None)?;
        let hov_b = dc.CreateSolidColorBrush(&hover_fill, None)?;
        Ok([ink_b, muted_b, hov_b])
    }
}

fn draw_tray_icons(
    dc: &ID2D1DeviceContext,
    tray_icons: &[(RectF, &TrayIconEntry)],
    rb: RectF,
    right_hover: Option<HitTarget>,
    s: f32,
    hov_b: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
) -> Result<()> {
    // SAFETY: `update_right_panel` keeps `dc` between `BeginDraw` and `EndDraw` during this call,
    // as both helpers require. `hov_b` comes from the same `dc`.
    unsafe {
        for (i, (rc, entry)) in tray_icons.iter().enumerate() {
            let loc = RectF::new(rc.x - rb.x, rc.y - rb.y, rc.w, rc.h);
            if right_hover == Some(HitTarget::TrayIcon(i)) {
                draw_round_rect(dc, loc, 6.0 * s, hov_b);
            }
            if let Some(bmp) = &entry.icon {
                let pad = 3.0 * s;
                let dest = D2D_RECT_F {
                    left: loc.x + pad,
                    top: loc.y + pad,
                    right: loc.right() - pad,
                    bottom: loc.bottom() - pad,
                };
                draw_bitmap(dc, bmp, dest, 1.0)?;
            }
        }
    }
    Ok(())
}

fn draw_caption_pill(
    dc: &ID2D1DeviceContext,
    light_theme: bool,
    wtext: &[u16],
    fmt: &IDWriteTextFormat,
    (cap_w, cap_h): (f32, f32),
) -> Result<()> {
    let bg_col = if light_theme {
        d2d_rgba(0.97, 0.98, 1.0, 0.95)
    } else {
        d2d_rgba(0.11, 0.12, 0.15, 0.93)
    };
    let rim_col = if light_theme {
        d2d_rgba(0.0, 0.0, 0.0, 0.14)
    } else {
        d2d_rgba(1.0, 1.0, 1.0, 0.24)
    };
    let txt_col = if light_theme {
        d2d_rgba(0.07, 0.08, 0.10, 0.96)
    } else {
        d2d_rgba(0.97, 0.98, 1.0, 0.98)
    };
    // SAFETY: `redraw_caption` keeps `dc` between `BeginDraw` and `EndDraw` during this call. `rr`
    // and the colors are live locals, and `wtext` is passed as a slice with its length.
    unsafe {
        let bg = dc.CreateSolidColorBrush(&bg_col, None)?;
        let rim = dc.CreateSolidColorBrush(&rim_col, None)?;
        let txt = dc.CreateSolidColorBrush(&txt_col, None)?;
        let rr = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: 0.5,
                top: 0.5,
                right: cap_w - 0.5,
                bottom: cap_h - 0.5,
            },
            radiusX: (cap_h - 1.0) * 0.5,
            radiusY: (cap_h - 1.0) * 0.5,
        };
        dc.FillRoundedRectangle(&rr, &bg);
        dc.DrawRoundedRectangle(&rr, &rim, 1.0, None);
        dc.DrawText(
            wtext,
            fmt,
            &rr.rect,
            &txt,
            D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
            DWRITE_MEASURING_MODE_NATURAL,
        );
    }
    Ok(())
}

unsafe fn draw_round_rect(
    dc: &ID2D1DeviceContext,
    rc: RectF,
    r: f32,
    brush: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
) {
    let rr = D2D1_ROUNDED_RECT {
        rect: D2D_RECT_F {
            left: rc.x,
            top: rc.y,
            right: rc.right(),
            bottom: rc.bottom(),
        },
        radiusX: r,
        radiusY: r,
    };
    // SAFETY: The caller keeps `dc` drawing and passes a brush from the same `dc`. `rr` is a live
    // local.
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
    // SAFETY: `hbitmap_to_bgra` is the only code that builds an `IconBitmap`, and its `bgra` holds
    // `width * height * 4` bytes. Direct2D reads exactly `height` rows of `width * 4` bytes and
    // copies them. The caller keeps `dc` drawing.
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

unsafe fn draw_windows_logo(
    dc: &ID2D1DeviceContext,
    rc: RectF,
    s: f32,
    brush: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
) {
    let sz = 16.0 * s;
    let gap = 2.0 * s;
    let pane = (sz - gap) * 0.5;
    let x0 = rc.center_x() - sz * 0.5;
    let y0 = rc.center_y() - sz * 0.5;
    let cr = 1.5 * s;
    for (gx, gy) in [
        (0.0, 0.0),
        (pane + gap, 0.0),
        (0.0, pane + gap),
        (pane + gap, pane + gap),
    ] {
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
        // SAFETY: `update_left_panel` keeps `dc` drawing and passes a brush from the same `dc`.
        // `rr` is a live local of this loop pass.
        unsafe {
            dc.FillRoundedRectangle(&rr, brush);
        }
    }
}

unsafe fn draw_search_glyph(
    dc: &ID2D1DeviceContext,
    rc: RectF,
    s: f32,
    brush: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
) {
    let cx = rc.center_x() - 1.5 * s;
    let cy = rc.center_y() - 1.5 * s;
    let r = 5.5 * s;
    // SAFETY: `update_left_panel` keeps `dc` drawing and passes a brush from the same `dc`. The
    // ellipse lives until `DrawEllipse` returns.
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
    s: f32,
    brush: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
) {
    let cx = rc.center_x();
    let cy = rc.center_y();
    let d = 3.5 * s;
    let dir = if edge == DockEdge::Top { 1.0 } else { -1.0 };
    // SAFETY: `draw_right_controls` keeps `dc` drawing and passes a brush from the same `dc`. Both
    // lines take their points by value.
    unsafe {
        dc.DrawLine(
            v2(cx - d, cy - dir * d * 0.5),
            v2(cx, cy + dir * d * 0.5),
            brush,
            1.5 * s,
            None,
        );
        dc.DrawLine(
            v2(cx, cy + dir * d * 0.5),
            v2(cx + d, cy - dir * d * 0.5),
            brush,
            1.5 * s,
            None,
        );
    }
}

unsafe fn draw_volume_glyph(
    dc: &ID2D1DeviceContext,
    rc: RectF,
    volume: u8,
    muted: bool,
    s: f32,
    brush: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
) {
    let cx = rc.center_x();
    let cy = rc.center_y();
    let body = D2D_RECT_F {
        left: cx - 7.0 * s,
        top: cy - 3.0 * s,
        right: cx - 3.5 * s,
        bottom: cy + 3.0 * s,
    };
    // SAFETY: `draw_right_controls` keeps `dc` drawing and passes a brush from the same `dc`.
    // `body` is a live local, and the lines take their points by value.
    unsafe {
        dc.FillRectangle(&body, brush);
        dc.DrawLine(
            v2(cx - 3.5 * s, cy - 3.0 * s),
            v2(cx + 0.5 * s, cy - 6.0 * s),
            brush,
            1.6 * s,
            None,
        );
        dc.DrawLine(
            v2(cx + 0.5 * s, cy - 6.0 * s),
            v2(cx + 0.5 * s, cy + 6.0 * s),
            brush,
            1.6 * s,
            None,
        );
        dc.DrawLine(
            v2(cx + 0.5 * s, cy + 6.0 * s),
            v2(cx - 3.5 * s, cy + 3.0 * s),
            brush,
            1.6 * s,
            None,
        );
        if muted || volume == 0 {
            dc.DrawLine(
                v2(cx + 3.0 * s, cy - 3.0 * s),
                v2(cx + 7.5 * s, cy + 3.0 * s),
                brush,
                1.5 * s,
                None,
            );
            dc.DrawLine(
                v2(cx + 7.5 * s, cy - 3.0 * s),
                v2(cx + 3.0 * s, cy + 3.0 * s),
                brush,
                1.5 * s,
                None,
            );
        } else {
            dc.DrawLine(
                v2(cx + 3.5 * s, cy - 2.5 * s),
                v2(cx + 3.5 * s, cy + 2.5 * s),
                brush,
                1.5 * s,
                None,
            );
            if volume >= 50 {
                dc.DrawLine(
                    v2(cx + 6.5 * s, cy - 4.8 * s),
                    v2(cx + 6.5 * s, cy + 4.8 * s),
                    brush,
                    1.5 * s,
                    None,
                );
            }
        }
    }
}

unsafe fn draw_network_glyph(
    dc: &ID2D1DeviceContext,
    rc: RectF,
    online: bool,
    s: f32,
    ink: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
    muted: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
) {
    let cx = rc.center_x();
    let cy = rc.center_y();
    let b = if online { ink } else { muted };
    // SAFETY: `draw_right_controls` keeps `dc` drawing, and both brushes come from the same `dc`.
    // `bar` is a live local of each loop pass.
    unsafe {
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
            dc.DrawLine(
                v2(cx - 6.0 * s, cy - 6.0 * s),
                v2(cx + 6.0 * s, cy + 6.0 * s),
                ink,
                1.5 * s,
                None,
            );
        }
    }
}

unsafe fn draw_gear_glyph(
    dc: &ID2D1DeviceContext,
    rc: RectF,
    s: f32,
    brush: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
) {
    let cx = rc.center_x();
    let cy = rc.center_y();
    let r_out = 5.2 * s;
    let r_in = 2.4 * s;
    // SAFETY: `draw_right_controls` keeps `dc` drawing and passes a brush from the same `dc`. The
    // ellipse lives until `DrawEllipse` returns, and the lines take their points by value.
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

#[expect(
    clippy::too_many_arguments,
    reason = "one caller passes the drawing context, both texts and both brushes"
)]
unsafe fn draw_clock(
    dc: &ID2D1DeviceContext,
    dwrite: &IDWriteFactory,
    rc: RectF,
    time_text: &str,
    date_text: &str,
    vertical: bool,
    s: f32,
    ink: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
    muted: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
) -> Result<()> {
    let time_fmt = create_text_format(dwrite, if vertical { 11.5 * s } else { 12.5 * s }, true)?;
    let date_fmt = create_text_format(dwrite, if vertical { 9.5 * s } else { 10.5 * s }, false)?;
    let tw: Vec<u16> = time_text.encode_utf16().collect();
    let dw: Vec<u16> = date_text.encode_utf16().collect();

    let top_rect = D2D_RECT_F {
        left: rc.x,
        top: rc.y + 3.0 * s,
        right: rc.right(),
        bottom: rc.y + rc.h * 0.54,
    };
    let bot_rect = D2D_RECT_F {
        left: rc.x,
        top: rc.y + rc.h * 0.50,
        right: rc.right(),
        bottom: rc.bottom() - 2.0 * s,
    };
    // SAFETY: `draw_right_controls` keeps `dc` drawing, and both brushes come from the same `dc`.
    // `tw` and `dw` are passed as slices with their lengths, and both rectangles are live locals.
    unsafe {
        dc.DrawText(
            &tw,
            &time_fmt,
            &top_rect,
            ink,
            D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
            DWRITE_MEASURING_MODE_NATURAL,
        );
        dc.DrawText(
            &dw,
            &date_fmt,
            &bot_rect,
            muted,
            D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
            DWRITE_MEASURING_MODE_NATURAL,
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
    // SAFETY: The font and locale names are static NUL-terminated strings. `fmt` is a new format
    // object that holds its own reference.
    unsafe {
        let fmt = dwrite
            .CreateTextFormat(
                w!("Segoe UI Variable Text"),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!(""),
            )
            .or_else(|_| {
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
        // SAFETY: The class and window names are static strings, and `STATIC` is a system class.
        // The `None` parameters are optional.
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
                // SAFETY: The test created this window on the same thread, and `Guard` is its only
                // owner, so it is destroyed once. `renderer` is declared after `_guard`, so it is
                // dropped first.
                unsafe {
                    let _ = DestroyWindow(self.0);
                }
            }
        }
        let _guard = Guard(hwnd);

        let mut renderer = DockRenderer::new(hwnd, false, DockEdge::Bottom, 18.0, true)?;
        let status = SystemStatus::default();
        for edge in DockEdge::ALL {
            let (w, h) = if edge.is_vertical() {
                (160, 640)
            } else {
                (640, 160)
            };
            let lp = Some(RectF::new(10.0, 90.0, 80.0, 56.0));
            let rp = Some(RectF::new(470.0, 90.0, 160.0, 56.0));
            let frame = FrameDraw {
                width: w,
                height: h,
                scale: 1.0,
                edge,
                light_theme: edge == DockEdge::Top,
                corner_radius: 18.0,
                shimmer: true,
                visible: true,
                left_pill: lp,
                middle_pill: RectF::new(120.0, 80.0, 320.0, 66.0),
                right_pill: rp,
                left_box: lp,
                right_box: rp,
                start_btn: Some(RectF::new(16.0, 100.0, 32.0, 32.0)),
                search_btn: Some(RectF::new(52.0, 100.0, 32.0, 32.0)),
                slots: &[],
                items: &[],
                item_keys: &[],
                item_bitmaps: &[],
                dragging_slot: None,
                tray_gen: 0,
                tray_icons: &[],
                tray_overflow_btn: Some(RectF::new(478.0, 106.0, 18.0, 22.0)),
                volume_btn: Some(RectF::new(500.0, 104.0, 26.0, 26.0)),
                network_btn: Some(RectF::new(528.0, 104.0, 24.0, 26.0)),
                clock_rect: Some(RectF::new(554.0, 98.0, 56.0, 38.0)),
                settings_btn: Some(RectF::new(612.0, 106.0, 22.0, 22.0)),
                show_tray_clock: true,
                status: &status,
                hovered: Some(HitTarget::StartButton),
                hover_caption: Some(("Start", RectF::new(16.0, 100.0, 32.0, 32.0))),
            };
            renderer.render(&frame)?;
        }
        Ok(())
    }
}
