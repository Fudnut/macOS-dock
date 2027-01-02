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
    AnimationIterationBehavior, CompositionBitmapInterpolationMode, CompositionBrush,
    CompositionColorBrush, CompositionColorSpace, CompositionGraphicsDevice,
    CompositionLinearGradientBrush, CompositionRoundedRectangleGeometry, CompositionSurfaceBrush,
    Compositor, ContainerVisual, ShapeVisual, SpriteVisual, Vector2KeyFrameAnimation, Visual,
};
use windows::Win32::Foundation::{HMODULE, HWND, POINT};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_PROPERTIES1, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_ELLIPSE,
    D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, D2D1_ROUNDED_RECT, D2D1CreateDevice,
    ID2D1DeviceContext, ID2D1RenderTarget, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_METRICS, DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory, IDWriteFactory,
    IDWriteTextFormat,
};
use windows::Win32::Graphics::Dwm::DWMWA_USE_HOSTBACKDROPBRUSH;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::WinRT::Composition::{
    ICompositionDrawingSurfaceInterop, ICompositorDesktopInterop, ICompositorInterop,
};
use windows::Win32::System::WinRT::{
    CreateDispatcherQueueController, DQTAT_COM_STA, DQTYPE_THREAD_CURRENT, DispatcherQueueOptions,
};
use windows::core::{HSTRING, Interface, Param, h, w};
use windows_numerics::{Matrix3x2, Vector2, Vector3};

use crate::app::{Controls, HitTarget, RenderedSlot};

const ICON_SIDE: f32 = 128.0;

const fn pick<T: Copy>(light_theme: bool, light: T, dark: T) -> T {
    if light_theme { light } else { dark }
}

const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color {
    Color {
        A: a,
        R: r,
        G: g,
        B: b,
    }
}

pub const fn d2d_rgba(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}

const fn v2(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}

pub fn round_rect(rect: RectF, radius: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT {
        rect: d2d_rect(rect),
        radiusX: radius,
        radiusY: radius,
    }
}

fn d2d_rect(rect: RectF) -> D2D_RECT_F {
    D2D_RECT_F {
        left: rect.x,
        top: rect.y,
        right: rect.right(),
        bottom: rect.bottom(),
    }
}

fn place(visual: &impl Interface, rect: RectF) -> Result<()> {
    let visual: Visual = visual.cast()?;
    visual.SetOffset(Vector3 {
        X: rect.x,
        Y: rect.y,
        Z: 0.0,
    })?;
    visual.SetSize(v2(rect.w, rect.h))?;
    Ok(())
}

fn resize_outline(
    geometry: &CompositionRoundedRectangleGeometry,
    rect: RectF,
    radius: f32,
    inset: f32,
) -> Result<()> {
    geometry.SetSize(v2(rect.w - inset * 2.0, rect.h - inset * 2.0))?;
    geometry.SetCornerRadius(v2(radius - inset, radius - inset))?;
    Ok(())
}

fn add_layer(
    compositor: &Compositor,
    parent: &ContainerVisual,
    brush: impl Param<CompositionBrush>,
) -> Result<()> {
    let layer = compositor.CreateSpriteVisual()?;
    layer.SetRelativeSizeAdjustment(v2(1.0, 1.0))?;
    layer.SetBrush(brush)?;
    parent.Children()?.InsertAtTop(&layer)?;
    Ok(())
}

fn white_gradient(
    compositor: &Compositor,
    (start, end): (Vector2, Vector2),
    alphas: &[(f32, u8)],
) -> Result<CompositionLinearGradientBrush> {
    let brush = compositor.CreateLinearGradientBrush()?;
    brush.SetStartPoint(start)?;
    brush.SetEndPoint(end)?;
    let stops = brush.ColorStops()?;
    for &(offset, alpha) in alphas {
        let color = rgba(255, 255, 255, alpha);
        stops.Append(&compositor.CreateColorGradientStopWithOffsetAndColor(offset, color)?)?;
    }
    Ok(brush)
}

fn sheen_axis(edge: DockEdge) -> (Vector2, Vector2) {
    match edge {
        DockEdge::Bottom => (v2(0.0, 0.0), v2(0.0, 1.0)),
        DockEdge::Top => (v2(0.0, 1.0), v2(0.0, 0.0)),
        DockEdge::Left => (v2(1.0, 0.0), v2(0.0, 0.0)),
        DockEdge::Right => (v2(0.0, 0.0), v2(1.0, 0.0)),
    }
}

#[derive(Clone, Copy, PartialEq)]
struct GlassStyle {
    light: bool,
    edge: DockEdge,
    shimmer: bool,
}

struct Shimmer {
    brush: CompositionLinearGradientBrush,
    sweeps: [(&'static HSTRING, Vector2KeyFrameAnimation); 2],
}

struct GlassPill {
    root: ContainerVisual,
    glass_clip: CompositionRoundedRectangleGeometry,
    outlines: [(CompositionRoundedRectangleGeometry, f32); 2],
    shimmer: Option<Shimmer>,
    shimmer_running: bool,
}

impl GlassPill {
    fn new(compositor: &Compositor, style: GlassStyle) -> Result<Self> {
        let glass = compositor.CreateContainerVisual()?;
        glass.SetRelativeSizeAdjustment(v2(1.0, 1.0))?;
        let glass_clip = compositor.CreateRoundedRectangleGeometry()?;
        glass.SetClip(&compositor.CreateGeometricClipWithGeometry(&glass_clip)?)?;

        if let Ok(backdrop) = compositor.CreateHostBackdropBrush() {
            add_layer(compositor, &glass, &backdrop)?;
        }
        let tint = pick(style.light, rgba(246, 248, 252, 165), rgba(22, 23, 28, 152));
        let tint = compositor.CreateColorBrushWithColor(tint)?;
        add_layer(compositor, &glass, &tint)?;
        let sheen = [(0.0, pick(style.light, 86, 42)), (0.22, 0)];
        let sheen = white_gradient(compositor, sheen_axis(style.edge), &sheen)?;
        add_layer(compositor, &glass, &sheen)?;
        let shimmer = if style.shimmer {
            Some(add_shimmer(compositor, &glass, style)?)
        } else {
            None
        };

        let rim_visual = compositor.CreateShapeVisual()?;
        rim_visual.SetRelativeSizeAdjustment(v2(1.0, 1.0))?;
        let outlines = add_outlines(compositor, &rim_visual, style.light)?;

        let root = compositor.CreateContainerVisual()?;
        root.Children()?.InsertAtTop(&glass)?;
        root.Children()?.InsertAtTop(&rim_visual)?;
        Ok(Self {
            root,
            glass_clip,
            outlines,
            shimmer,
            shimmer_running: false,
        })
    }

    fn update(&mut self, rect: Option<RectF>, radius: f32, run_shimmer: bool) -> Result<()> {
        self.root.SetIsVisible(rect.is_some())?;
        self.set_shimmer(run_shimmer && rect.is_some())?;
        let Some(r) = rect else {
            return Ok(());
        };
        let radius = radius.min(r.w * 0.5).min(r.h * 0.5).max(4.0);
        place(&self.root, r)?;
        resize_outline(&self.glass_clip, r, radius, 0.0)?;
        for (geometry, inset) in &self.outlines {
            resize_outline(geometry, r, radius, *inset)?;
        }
        Ok(())
    }

    fn set_shimmer(&mut self, run: bool) -> Result<()> {
        if run == self.shimmer_running {
            return Ok(());
        }
        if let Some(Shimmer { brush, sweeps }) = &self.shimmer {
            for (property, sweep) in sweeps {
                if run {
                    brush.StartAnimation(property, sweep)?;
                } else {
                    brush.StopAnimation(property)?;
                }
            }
        }
        self.shimmer_running = run;
        Ok(())
    }
}

fn add_shimmer(
    compositor: &Compositor,
    glass: &ContainerVisual,
    style: GlassStyle,
) -> Result<Shimmer> {
    let point = |along, across| match style.edge.is_vertical() {
        true => v2(across, along),
        false => v2(along, across),
    };
    let (start, end) = (point(-0.6, 0.0), point(-0.1, 0.3));
    let alphas = [(0.38, 0), (0.5, pick(style.light, 34, 20)), (0.62, 0)];
    let brush = white_gradient(compositor, (start, end), &alphas)?;
    add_layer(compositor, glass, &brush)?;
    let sweeps = [
        (
            h!("StartPoint"),
            sweep_animation(compositor, start, point(1.1, 0.7))?,
        ),
        (
            h!("EndPoint"),
            sweep_animation(compositor, end, point(1.6, 1.0))?,
        ),
    ];
    Ok(Shimmer { brush, sweeps })
}

fn sweep_animation(
    compositor: &Compositor,
    from: Vector2,
    to: Vector2,
) -> Result<Vector2KeyFrameAnimation> {
    let anim = compositor.CreateVector2KeyFrameAnimation()?;
    anim.InsertKeyFrame(0.0, from)?;
    anim.InsertKeyFrame(1.0, to)?;
    anim.SetDuration(TimeSpan {
        Duration: 54_000_000,
    })?;
    anim.SetIterationBehavior(AnimationIterationBehavior::Forever)?;
    Ok(anim)
}

fn add_outlines(
    compositor: &Compositor,
    visual: &ShapeVisual,
    light: bool,
) -> Result<[(CompositionRoundedRectangleGeometry, f32); 2]> {
    let bevel = compositor.CreateColorBrushWithColor(rgba(0, 0, 0, pick(light, 26, 68)))?;
    let [a, b, c, d] = pick(light, [170, 95, 70, 130], [105, 48, 34, 72]);
    let diagonal = (v2(0.0, 0.0), v2(1.0, 1.0));
    let alphas = [(0.0, a), (0.35, b), (0.65, c), (1.0, d)];
    let rim = white_gradient(compositor, diagonal, &alphas)?;
    rim.SetInterpolationSpace(CompositionColorSpace::RgbLinear)?;
    Ok([
        add_outline(compositor, visual, &bevel, 1.0, 2.0)?,
        add_outline(compositor, visual, &rim, 1.25, 0.625)?,
    ])
}

fn add_outline(
    compositor: &Compositor,
    visual: &ShapeVisual,
    brush: impl Param<CompositionBrush>,
    stroke: f32,
    inset: f32,
) -> Result<(CompositionRoundedRectangleGeometry, f32)> {
    let geometry = compositor.CreateRoundedRectangleGeometry()?;
    geometry.SetOffset(v2(inset, inset))?;
    let shape = compositor.CreateSpriteShapeWithGeometry(&geometry)?;
    shape.SetStrokeBrush(brush)?;
    shape.SetStrokeThickness(stroke)?;
    visual.Shapes()?.Append(&shape)?;
    Ok((geometry, inset))
}

/// Pooled GPU visual for one dock slot (icon sprite + running indicator dot).
struct SlotVisual {
    icon: SpriteVisual,
    dot: SpriteVisual,
    dot_clip: CompositionRoundedRectangleGeometry,
    bound_key: Option<String>,
}

impl SlotVisual {
    fn new(compositor: &Compositor, layer: &ContainerVisual) -> Result<Self> {
        let icon = compositor.CreateSpriteVisual()?;
        let dot = compositor.CreateSpriteVisual()?;
        let dot_clip = compositor.CreateRoundedRectangleGeometry()?;
        dot.SetClip(&compositor.CreateGeometricClipWithGeometry(&dot_clip)?)?;
        layer.Children()?.InsertAtTop(&dot)?;
        layer.Children()?.InsertAtTop(&icon)?;
        Ok(Self {
            icon,
            dot,
            dot_clip,
            bound_key: None,
        })
    }
}

/// Cache key for localized left/right panel redraws so we NEVER redraw during icon magnification!
#[derive(PartialEq)]
struct PanelsKey {
    sizes: [Option<(f32, f32)>; 2],
    light: bool,
    edge: DockEdge,
    hovered: Option<HitTarget>,
    tray: (u64, usize, bool),
    status: SystemStatus,
}

/// Everything needed to update the GPU compositor tree in one frame.
pub struct FrameDraw<'a> {
    pub width: f32,
    pub height: f32,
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
    pub controls: Controls,
    pub slots: &'a [RenderedSlot],
    pub items: &'a [DockItem],
    pub item_keys: &'a [IconSource],
    pub item_bitmaps: &'a [Option<&'a IconBitmap>],
    pub dragged: Option<(usize, RectF)>,
    pub tray_gen: u64,
    pub tray_icons: &'a [(RectF, &'a TrayIconEntry)],
    pub status: &'a SystemStatus,
    pub hovered: Option<HitTarget>,
    pub hover_caption: Option<(&'a str, RectF)>,
}

struct Palette {
    dot_active: CompositionColorBrush,
    dot_running: CompositionColorBrush,
    divider: CompositionColorBrush,
}

/// Complete WinRT Composition + Hardware Direct2D/DirectWrite GPU rendering engine.
pub struct DockRenderer {
    _dispatcher: windows::System::DispatcherQueueController,
    compositor: Compositor,
    _target: DesktopWindowTarget,
    graphics: CompositionGraphicsDevice,
    dwrite: IDWriteFactory,

    glass_layer: ContainerVisual,
    glass: Vec<GlassPill>,
    glass_style: Option<GlassStyle>,

    // Localized panel sprites (redrawn ONLY when content/status/hover changes)
    panels: [SpriteVisual; 2],
    panels_key: Option<PanelsKey>,

    // Unified-mode thin section dividers (native color sprites)
    dividers: [SpriteVisual; 2],

    // Pooled per-slot GPU visuals (icons + running indicator dots)
    slots_layer: ContainerVisual,
    slot_pool: Vec<SlotVisual>,
    icon_brushes: HashMap<String, CompositionSurfaceBrush>,

    // Shared solid color brushes for dots & dividers
    palettes: [Palette; 2],

    // Floating hover caption sprite (redrawn only when label text changes)
    caption_visual: SpriteVisual,
    caption_key: Option<(String, bool, f32)>,
    caption_rect: Option<RectF>,
}

impl DockRenderer {
    pub fn new(hwnd: HWND) -> Result<Self> {
        dock_win::set_window_attribute(hwnd, DWMWA_USE_HOSTBACKDROPBRUSH, 1);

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

        let dxgi: IDXGIDevice = create_d3d11_device()?.cast()?;
        // SAFETY: `dxgi` is a live interface of the Direct3D device created above, which has the
        // BGRA support that Direct2D needs. The `None` properties are optional.
        let d2d = unsafe { D2D1CreateDevice(&dxgi, None)? };
        let comp_interop: ICompositorInterop = compositor.cast()?;
        // SAFETY: `d2d` is a live Direct2D device, which is a type of rendering device that this
        // call accepts. `graphics` holds its own reference.
        let graphics = unsafe { comp_interop.CreateGraphicsDevice(&d2d)? };

        let root = compositor.CreateContainerVisual()?;
        target.SetRoot(&root)?;
        let children = root.Children()?;
        let sprite = || -> Result<SpriteVisual> {
            let visual = compositor.CreateSpriteVisual()?;
            children.InsertAtTop(&visual)?;
            Ok(visual)
        };
        let glass_layer = compositor.CreateContainerVisual()?;
        children.InsertAtTop(&glass_layer)?;
        let dividers = [sprite()?, sprite()?];
        let panels = [sprite()?, sprite()?];
        let slots_layer = compositor.CreateContainerVisual()?;
        children.InsertAtTop(&slots_layer)?;
        let caption_visual = sprite()?;

        let brush = |r, g, b, a| compositor.CreateColorBrushWithColor(rgba(r, g, b, a));
        let palettes = [
            Palette {
                dot_active: brush(115, 200, 255, 250)?,
                dot_running: brush(242, 246, 255, 205)?,
                divider: brush(255, 255, 255, 52)?,
            },
            Palette {
                dot_active: brush(25, 115, 242, 245)?,
                dot_running: brush(38, 45, 56, 185)?,
                divider: brush(0, 0, 0, 44)?,
            },
        ];

        Ok(Self {
            _dispatcher: dispatcher,
            compositor,
            _target: target,
            graphics,
            dwrite: dwrite_factory()?,
            glass_layer,
            glass: Vec::new(),
            glass_style: None,
            panels,
            panels_key: None,
            dividers,
            slots_layer,
            slot_pool: Vec::new(),
            icon_brushes: HashMap::new(),
            palettes,
            caption_visual,
            caption_key: None,
            caption_rect: None,
        })
    }

    pub fn clear_icon_brushes(&mut self) {
        self.icon_brushes.clear();
        for slot in &mut self.slot_pool {
            slot.bound_key = None;
        }
    }

    /// Returns the window-local bounds of the currently visible hover caption (if any).
    pub fn caption_bounds(&self) -> Option<RectF> {
        self.caption_rect
    }

    fn rebuild_glass_if_needed(&mut self, style: GlassStyle) -> Result<()> {
        if self.glass_style == Some(style) {
            return Ok(());
        }
        let children = self.glass_layer.Children()?;
        children.RemoveAll()?;
        self.glass.clear();
        for _ in 0..3 {
            let pill = GlassPill::new(&self.compositor, style)?;
            children.InsertAtTop(&pill.root)?;
            self.glass.push(pill);
        }
        self.glass_style = Some(style);
        Ok(())
    }

    fn draw_surface(
        &self,
        width: f32,
        height: f32,
        draw: impl FnOnce(&ID2D1DeviceContext) -> Result<()>,
    ) -> Result<CompositionSurfaceBrush> {
        let surface = self.graphics.CreateDrawingSurface(
            Size {
                Width: width,
                Height: height,
            },
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            DirectXAlphaMode::Premultiplied,
        )?;
        let interop: ICompositionDrawingSurfaceInterop = surface.cast()?;
        let mut offset = POINT::default();
        // SAFETY: `graphics` is made from a Direct2D device, so `BeginDraw` can return an
        // `ID2D1DeviceContext`. `offset` is a live local. `draw` returns its errors as a value, so
        // `EndDraw` always follows `BeginDraw`.
        unsafe {
            let dc: ID2D1DeviceContext = interop.BeginDraw(None, &mut offset)?;
            dc.SetDpi(96.0, 96.0);
            dc.SetTransform(&Matrix3x2::translation(offset.x as f32, offset.y as f32));
            dc.Clear(None);
            let drawn = draw(&dc);
            interop.EndDraw()?;
            drawn?;
        }
        Ok(self.compositor.CreateSurfaceBrushWithSurface(&surface)?)
    }

    fn icon_brush(
        &mut self,
        key: &str,
        bmp: Option<&IconBitmap>,
        label: &str,
    ) -> Result<CompositionSurfaceBrush> {
        if let Some(brush) = self.icon_brushes.get(key) {
            return Ok(brush.clone());
        }
        // Upload icon ONCE into a crisp 128×128 GPU CompositionDrawingSurface!
        let brush = self.draw_surface(ICON_SIDE, ICON_SIDE, |dc| {
            let shadow = solid(dc, d2d_rgba(0.0, 0.0, 0.0, 0.24))?;
            let shadow_shape = D2D1_ELLIPSE {
                point: v2(ICON_SIDE * 0.5, ICON_SIDE * 0.94),
                radiusX: ICON_SIDE * 0.34,
                radiusY: ICON_SIDE * 0.045,
            };
            // SAFETY: `draw_surface` keeps `dc` drawing, and `shadow` comes from the same `dc`. The
            // ellipse is a live local.
            unsafe { dc.FillEllipse(&shadow_shape, &shadow) };
            if let Some(bmp) = bmp {
                return draw_bitmap(dc, bmp, RectF::new(4.0, 2.0, 120.0, 120.0));
            }
            let tile = RectF::new(8.0, 6.0, 112.0, 112.0);
            let fill = solid(dc, d2d_rgba(0.24, 0.45, 0.88, 0.94))?;
            fill_round_rect(dc, tile, 26.0, &fill);
            let letter: String = label.chars().take(1).flat_map(char::to_uppercase).collect();
            let format = text_format(&self.dwrite, 54.0, DWRITE_FONT_WEIGHT_SEMI_BOLD)?;
            let ink = solid(dc, d2d_rgba(1.0, 1.0, 1.0, 0.96))?;
            draw_text(dc, &letter, &format, tile, &ink);
            Ok(())
        })?;
        brush.SetBitmapInterpolationMode(CompositionBitmapInterpolationMode::Linear)?;
        self.icon_brushes.insert(key.to_string(), brush.clone());
        Ok(brush)
    }

    fn update_panels(&mut self, f: &FrameDraw<'_>) -> Result<()> {
        let bounds = [f.left_box, f.right_box]
            .map(|b| b.map(|b| RectF::new(b.x, b.y, b.w.ceil(), b.h.ceil())));
        for (visual, bounds) in self.panels.iter().zip(bounds) {
            visual.SetIsVisible(bounds.is_some())?;
            if let Some(bounds) = bounds {
                place(visual, bounds)?;
            }
        }
        let key = PanelsKey {
            sizes: bounds.map(|b| b.map(|b| (b.w, b.h))),
            light: f.light_theme,
            edge: f.edge,
            hovered: f
                .hovered
                .filter(|t| !matches!(t, HitTarget::Item(_) | HitTarget::GlassBackground)),
            tray: (
                f.tray_gen,
                f.tray_icons.len(),
                f.controls.tray_overflow.is_some(),
            ),
            status: f.status.clone(),
        };
        if self.panels_key.as_ref() == Some(&key) {
            return Ok(());
        }
        for (visual, bounds) in self.panels.iter().zip(bounds) {
            if let Some(bounds) = bounds {
                let brush = self.draw_surface(bounds.w, bounds.h, |dc| {
                    draw_controls(dc, &self.dwrite, f, bounds)
                })?;
                visual.SetBrush(&brush)?;
            }
        }
        self.panels_key = Some(key);
        Ok(())
    }

    fn update_caption(&mut self, f: &FrameDraw<'_>) -> Result<()> {
        self.caption_visual
            .SetIsVisible(f.hover_caption.is_some())?;
        self.caption_rect = None;
        let Some((text, anchor)) = f.hover_caption else {
            return Ok(());
        };
        let s = f.scale;
        let key = (ellipsize(text, 28), f.light_theme, s);
        if self.caption_key.as_ref() != Some(&key) {
            self.redraw_caption(f, &key.0)?;
            self.caption_key = Some(key);
        }

        let Vector2 { X: w, Y: h } = self.caption_visual.Size()?;
        let (gap, margin) = (7.0 * s, 4.0 * s);
        let (mut x, mut y) = (anchor.center_x() - w * 0.5, anchor.center_y() - h * 0.5);
        match f.edge {
            DockEdge::Bottom => y = anchor.y - gap - h,
            DockEdge::Top => y = anchor.bottom() + gap,
            DockEdge::Left => x = anchor.right() + gap,
            DockEdge::Right => x = anchor.x - gap - w,
        }
        x = x.clamp(margin, (f.width - w - margin).max(margin));
        y = y.clamp(margin, (f.height - h - margin).max(margin));
        let rect = RectF::new(x, y, w, h);
        place(&self.caption_visual, rect)?;
        self.caption_rect = Some(rect);
        Ok(())
    }

    fn redraw_caption(&self, f: &FrameDraw<'_>, text: &str) -> Result<()> {
        let (s, light) = (f.scale, f.light_theme);
        let format = text_format(&self.dwrite, 12.0 * s, DWRITE_FONT_WEIGHT_SEMI_BOLD)?;
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut metrics = DWRITE_TEXT_METRICS::default();
        // SAFETY: `wide` is passed as a slice with its length, and the layout copies the text.
        // `metrics` is a live local of the structure type that `GetMetrics` fills.
        unsafe {
            self.dwrite
                .CreateTextLayout(&wide, &format, 260.0 * s, 32.0 * s)?
                .GetMetrics(&mut metrics)?;
        }
        let w = (metrics.widthIncludingTrailingWhitespace + 24.0 * s)
            .max(44.0 * s)
            .ceil();
        let h = (26.0 * s).ceil();

        let brush = self.draw_surface(w, h, |dc| {
            let pill = RectF::new(0.5, 0.5, w - 1.0, h - 1.0);
            let fill = pick(
                light,
                d2d_rgba(0.97, 0.98, 1.0, 0.95),
                d2d_rgba(0.11, 0.12, 0.15, 0.93),
            );
            let rim = pick(
                light,
                d2d_rgba(0.0, 0.0, 0.0, 0.14),
                d2d_rgba(1.0, 1.0, 1.0, 0.24),
            );
            let ink = pick(
                light,
                d2d_rgba(0.07, 0.08, 0.10, 0.96),
                d2d_rgba(0.97, 0.98, 1.0, 0.98),
            );
            fill_round_rect(dc, pill, pill.h * 0.5, &solid(dc, fill)?);
            let rim = solid(dc, rim)?;
            // SAFETY: `draw_surface` keeps `dc` drawing, and `rim` comes from the same `dc`.
            unsafe { dc.DrawRoundedRectangle(&round_rect(pill, pill.h * 0.5), &rim, 1.0, None) };
            draw_text(dc, text, &format, pill, &solid(dc, ink)?);
            Ok(())
        })?;
        self.caption_visual.SetBrush(&brush)?;
        self.caption_visual.SetSize(v2(w, h))?;
        Ok(())
    }

    fn update_section_dividers(&self, f: &FrameDraw<'_>) -> Result<()> {
        let unified = f.right_pill.is_none();
        let sections = [(f.left_box, true), (f.right_box, false)];
        for (visual, (section, after)) in self.dividers.iter().zip(sections) {
            let section = section.filter(|_| unified);
            visual.SetIsVisible(section.is_some())?;
            if let Some(section) = section {
                visual.SetBrush(&self.palettes[usize::from(f.light_theme)].divider)?;
                let rect = section_divider_rect(f.middle_pill, section, after, f.edge, f.scale);
                place(visual, rect)?;
            }
        }
        Ok(())
    }

    fn update_slot(&mut self, f: &FrameDraw<'_>, idx: usize) -> Result<()> {
        let item = &f.items[idx];
        let dragged = f.dragged.filter(|(slot, _)| *slot == idx);
        let mut rect = dragged.map_or(f.slots[idx].rect, |(_, rect)| rect);
        if matches!(item, DockItem::Separator) {
            self.slot_pool[idx].bound_key = None;
            let divider = &self.palettes[usize::from(f.light_theme)].divider;
            self.slot_pool[idx].icon.SetBrush(divider)?;
            rect = separator_rect(rect, f.edge, f.scale);
        } else {
            let key = format!("{:?}|{}", f.item_keys[idx], item.label());
            if self.slot_pool[idx].bound_key.as_ref() != Some(&key) {
                let brush = self.icon_brush(&key, f.item_bitmaps[idx], item.label())?;
                self.slot_pool[idx].icon.SetBrush(&brush)?;
                self.slot_pool[idx].bound_key = Some(key);
            }
        }
        let slot = &self.slot_pool[idx];
        place(&slot.icon, rect)?;
        slot.icon
            .SetOpacity(if dragged.is_some() { 0.85 } else { 1.0 })?;
        slot.icon.SetIsVisible(true)?;

        // Running app indicator dot
        let active = match item {
            DockItem::App(app) if app.is_running() && dragged.is_none() => Some(app.is_foreground),
            _ => None,
        };
        slot.dot.SetIsVisible(active.is_some())?;
        if let Some(active) = active {
            let palette = &self.palettes[usize::from(f.light_theme)];
            slot.dot.SetBrush(if active {
                &palette.dot_active
            } else {
                &palette.dot_running
            })?;
            let dot = running_dot_rect(rect, f.middle_pill, f.edge, active, f.scale);
            place(&slot.dot, dot)?;
            resize_outline(&slot.dot_clip, dot, dot.w.min(dot.h) * 0.5, 0.0)?;
        }
        Ok(())
    }

    /// Updates the entire GPU compositor visual tree in < 0.2 ms (zero pixel redraws while magnifying!).
    pub fn render(&mut self, f: &FrameDraw<'_>) -> Result<()> {
        self.rebuild_glass_if_needed(GlassStyle {
            light: f.light_theme,
            edge: f.edge,
            shimmer: f.shimmer,
        })?;

        // 1. Update glass pills (pure GPU transform/clip updates).
        let pills = [f.left_pill, Some(f.middle_pill), f.right_pill];
        for (glass, pill) in self.glass.iter_mut().zip(pills) {
            glass.update(pill, f.corner_radius * f.scale, f.visible && f.shimmer)?;
        }

        // 2. Update unified section dividers.
        self.update_section_dividers(f)?;

        // 3. Update localized Left & Right panels (only redraws if state/hover/clock changed!).
        self.update_panels(f)?;

        // 4. Grow slot visual pool if needed.
        while self.slot_pool.len() < f.items.len() {
            let slot = SlotVisual::new(&self.compositor, &self.slots_layer)?;
            self.slot_pool.push(slot);
        }

        // 5. Update every icon & separator SpriteVisual via pure GPU SetOffset/SetSize!
        for idx in 0..f.items.len() {
            self.update_slot(f, idx)?;
        }

        // Hide unused pooled slots.
        for slot in &self.slot_pool[f.items.len()..] {
            slot.icon.SetIsVisible(false)?;
            slot.dot.SetIsVisible(false)?;
        }

        // 6. Update floating hover caption.
        self.update_caption(f)
    }
}

fn section_divider_rect(pill: RectF, section: RectF, after: bool, edge: DockEdge, s: f32) -> RectF {
    let (gap, margin) = (7.0 * s, 12.0 * s);
    let (x, y) = if after {
        (section.right() + gap, section.bottom() + gap)
    } else {
        (section.x - gap, section.y - gap)
    };
    if edge.is_vertical() {
        RectF::new(pill.x + margin, y - 0.5 * s, pill.w - margin * 2.0, s)
    } else {
        RectF::new(x - 0.5 * s, pill.y + margin, s, pill.h - margin * 2.0)
    }
}

fn separator_rect(slot: RectF, edge: DockEdge, s: f32) -> RectF {
    if edge.is_vertical() {
        let y = slot.center_y() - 0.75 * s;
        RectF::new(slot.x + slot.w * 0.16, y, slot.w * 0.68, 1.5 * s)
    } else {
        let x = slot.center_x() - 0.75 * s;
        RectF::new(x, slot.y + slot.h * 0.16, 1.5 * s, slot.h * 0.68)
    }
}

fn running_dot_rect(icon: RectF, pill: RectF, edge: DockEdge, active: bool, s: f32) -> RectF {
    let length = if active { 14.0 * s } else { 4.5 * s };
    let (thickness, margin) = (3.0 * s, 2.5 * s);
    let x = icon.center_x() - length * 0.5;
    let y = icon.center_y() - length * 0.5;
    match edge {
        DockEdge::Bottom => RectF::new(x, pill.bottom() - margin - thickness, length, thickness),
        DockEdge::Top => RectF::new(x, pill.y + margin, length, thickness),
        DockEdge::Left => RectF::new(pill.x + margin, y, thickness, length),
        DockEdge::Right => RectF::new(pill.right() - margin - thickness, y, thickness, length),
    }
}

fn create_d3d11_device() -> Result<ID3D11Device> {
    // Prefer Hardware GPU for instant icon/panel surface uploads, fallback to WARP if unavailable.
    [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP]
        .into_iter()
        .find_map(|driver| {
            let mut device = None;
            // SAFETY: `device` is a live local for the one result that is requested. The null
            // software module is correct, because neither driver type is the software type.
            unsafe {
                D3D11CreateDevice(
                    None,
                    driver,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    None,
                )
            }
            .ok()?;
            device
        })
        .context("Could not initialize Direct3D 11 device")
}

struct Panel<'a> {
    dc: &'a ID2D1DeviceContext,
    bounds: RectF,
    scale: f32,
    hovered: Option<HitTarget>,
    hover_fill: ID2D1SolidColorBrush,
}

impl<'a> Panel<'a> {
    fn glyph(
        &self,
        rect: Option<RectF>,
        target: HitTarget,
        radius: f32,
        brush: &'a ID2D1SolidColorBrush,
    ) -> Option<Glyph<'a>> {
        let r = rect.filter(|r| self.bounds.contains(r.center_x(), r.center_y()))?;
        let rect = RectF::new(r.x - self.bounds.x, r.y - self.bounds.y, r.w, r.h);
        if self.hovered == Some(target) {
            fill_round_rect(self.dc, rect, radius * self.scale, &self.hover_fill);
        }
        Some(Glyph {
            dc: self.dc,
            brush,
            rect,
            scale: self.scale,
        })
    }
}

struct Glyph<'a> {
    dc: &'a ID2D1DeviceContext,
    brush: &'a ID2D1SolidColorBrush,
    rect: RectF,
    scale: f32,
}

impl Glyph<'_> {
    fn point(&self, (x, y): (f32, f32)) -> Vector2 {
        v2(
            self.rect.center_x() + x * self.scale,
            self.rect.center_y() + y * self.scale,
        )
    }

    fn path(&self, width: f32, points: &[(f32, f32)]) {
        for line in points.windows(2) {
            let (from, to) = (self.point(line[0]), self.point(line[1]));
            // SAFETY: `draw_controls` keeps `dc` drawing, and the brush comes from the same `dc`.
            unsafe {
                self.dc
                    .DrawLine(from, to, self.brush, width * self.scale, None);
            }
        }
    }

    fn ring(&self, center: (f32, f32), radius: f32, width: f32) {
        let ellipse = D2D1_ELLIPSE {
            point: self.point(center),
            radiusX: radius * self.scale,
            radiusY: radius * self.scale,
        };
        // SAFETY: `draw_controls` keeps `dc` drawing, and the brush comes from the same `dc`. The
        // ellipse is a live local.
        unsafe {
            self.dc
                .DrawEllipse(&ellipse, self.brush, width * self.scale, None);
        }
    }

    fn bar(&self, x: f32, y: f32, w: f32, h: f32, radius: f32) {
        let s = self.scale;
        let corner = self.point((x, y));
        let rect = RectF::new(corner.X, corner.Y, w * s, h * s);
        fill_round_rect(self.dc, rect, radius * s, self.brush);
    }
}

fn draw_controls(
    dc: &ID2D1DeviceContext,
    dwrite: &IDWriteFactory,
    f: &FrameDraw<'_>,
    bounds: RectF,
) -> Result<()> {
    let (light, s, controls) = (f.light_theme, f.scale, f.controls);
    let ink = pick(
        light,
        d2d_rgba(0.07, 0.08, 0.10, 0.92),
        d2d_rgba(0.96, 0.97, 0.99, 0.94),
    );
    let muted = pick(
        light,
        d2d_rgba(0.12, 0.14, 0.18, 0.62),
        d2d_rgba(0.85, 0.88, 0.94, 0.66),
    );
    let hover_fill = pick(
        light,
        d2d_rgba(0.0, 0.0, 0.0, 0.10),
        d2d_rgba(1.0, 1.0, 1.0, 0.16),
    );
    let (ink, muted) = (solid(dc, ink)?, solid(dc, muted)?);
    let panel = Panel {
        dc,
        bounds,
        scale: s,
        hovered: f.hovered,
        hover_fill: solid(dc, hover_fill)?,
    };

    if let Some(g) = panel.glyph(controls.start, HitTarget::StartButton, 9.0, &ink) {
        for (x, y) in [(-8.0, -8.0), (1.0, -8.0), (-8.0, 1.0), (1.0, 1.0)] {
            g.bar(x, y, 7.0, 7.0, 1.5);
        }
    }
    if let Some(g) = panel.glyph(controls.search, HitTarget::SearchButton, 9.0, &ink) {
        g.ring((-1.5, -1.5), 5.5, 1.7);
        g.path(1.9, &[(2.46, 2.46), (7.8, 7.8)]);
    }
    for (i, (rect, entry)) in f.tray_icons.iter().enumerate() {
        if let Some(Glyph { rect: r, .. }) =
            panel.glyph(Some(*rect), HitTarget::TrayIcon(i), 6.0, &ink)
            && let Some(bmp) = &entry.icon
        {
            let pad = 3.0 * s;
            let dest = RectF::new(r.x + pad, r.y + pad, r.w - pad * 2.0, r.h - pad * 2.0);
            draw_bitmap(dc, bmp, dest)?;
        }
    }
    if let Some(g) = panel.glyph(controls.tray_overflow, HitTarget::TrayOverflow, 6.0, &ink) {
        let tip = if f.edge == DockEdge::Top { 1.75 } else { -1.75 };
        g.path(1.5, &[(-3.5, -tip), (0.0, tip), (3.5, -tip)]);
    }
    if let Some(g) = panel.glyph(controls.volume, HitTarget::Volume, 7.0, &ink) {
        draw_volume(&g, f.status);
    }
    let signal = if f.status.online { &ink } else { &muted };
    if let Some(g) = panel.glyph(controls.network, HitTarget::Network, 7.0, signal) {
        for (x, h) in [(-5.5, 4.0), (-1.0, 7.5), (3.5, 11.0)] {
            g.bar(x, 5.5 - h, 2.6, h, 1.0);
        }
        if !f.status.online {
            Glyph { brush: &ink, ..g }.path(1.5, &[(-6.0, -6.0), (6.0, 6.0)]);
        }
    }
    if let Some(Glyph { rect: r, .. }) = panel.glyph(controls.clock, HitTarget::Clock, 8.0, &ink) {
        let (time_size, date_size) = if f.edge.is_vertical() {
            (11.5, 9.5)
        } else {
            (12.5, 10.5)
        };
        let format = text_format(dwrite, time_size * s, DWRITE_FONT_WEIGHT_SEMI_BOLD)?;
        let rect = RectF::new(r.x, r.y + 3.0 * s, r.w, r.h * 0.54 - 3.0 * s);
        draw_text(dc, &f.status.time_text, &format, rect, &ink);
        let format = text_format(dwrite, date_size * s, DWRITE_FONT_WEIGHT_MEDIUM)?;
        let rect = RectF::new(r.x, r.center_y(), r.w, r.h * 0.5 - 2.0 * s);
        draw_text(dc, &f.status.date_text, &format, rect, &muted);
    }
    if let Some(g) = panel.glyph(controls.settings, HitTarget::Settings, 7.0, &muted) {
        g.ring((0.0, 0.0), 2.4, 1.5);
        for i in 0..6 {
            let (sin, cos) = (i as f32 * std::f32::consts::FRAC_PI_3).sin_cos();
            g.path(1.8, &[(cos * 4.0, sin * 4.0), (cos * 6.6, sin * 6.6)]);
        }
    }
    Ok(())
}

fn draw_volume(g: &Glyph<'_>, status: &SystemStatus) {
    g.bar(-7.0, -3.0, 3.5, 6.0, 0.0);
    g.path(1.6, &[(-3.5, -3.0), (0.5, -6.0), (0.5, 6.0), (-3.5, 3.0)]);
    if status.muted || status.volume_percent == 0 {
        g.path(1.5, &[(3.0, -3.0), (7.5, 3.0)]);
        g.path(1.5, &[(7.5, -3.0), (3.0, 3.0)]);
        return;
    }
    g.path(1.5, &[(3.5, -2.5), (3.5, 2.5)]);
    if status.volume_percent >= 50 {
        g.path(1.5, &[(6.5, -4.8), (6.5, 4.8)]);
    }
}

pub fn ellipsize(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut short: String = text.chars().take(max_chars - 1).collect();
    short.push('…');
    short
}

pub fn solid(dc: &ID2D1RenderTarget, color: D2D1_COLOR_F) -> Result<ID2D1SolidColorBrush> {
    // SAFETY: `color` is a live parameter, and Direct2D copies it into the new brush.
    Ok(unsafe { dc.CreateSolidColorBrush(&color, None)? })
}

pub fn fill_round_rect(
    dc: &ID2D1RenderTarget,
    rect: RectF,
    radius: f32,
    brush: &ID2D1SolidColorBrush,
) {
    // SAFETY: Every caller passes a `dc` that is drawing and a brush from the same `dc`. The
    // rounded rectangle lives until the call returns.
    unsafe { dc.FillRoundedRectangle(&round_rect(rect, radius), brush) };
}

pub fn draw_text(
    dc: &ID2D1RenderTarget,
    text: &str,
    format: &IDWriteTextFormat,
    rect: RectF,
    brush: &ID2D1SolidColorBrush,
) {
    let wide: Vec<u16> = text.encode_utf16().collect();
    // SAFETY: Every caller passes a `dc` that is drawing and a brush from the same `dc`. `wide` is
    // passed as a slice with its length, and the rectangle lives until the call returns.
    unsafe {
        dc.DrawText(
            &wide,
            format,
            &d2d_rect(rect),
            brush,
            D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
            DWRITE_MEASURING_MODE_NATURAL,
        );
    }
}

pub fn draw_bitmap(dc: &ID2D1DeviceContext, bmp: &IconBitmap, dest: RectF) -> Result<()> {
    let size = D2D_SIZE_U {
        width: bmp.width,
        height: bmp.height,
    };
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        ..Default::default()
    };
    // SAFETY: `bgra` holds `width * height * 4` bytes in every `IconBitmap`. Direct2D reads exactly
    // `height` rows of `width * 4` bytes and copies them. The caller keeps `dc` drawing.
    unsafe {
        let bitmap =
            dc.CreateBitmap(size, Some(bmp.bgra.as_ptr().cast()), bmp.width * 4, &props)?;
        dc.DrawBitmap(
            &bitmap,
            Some(&d2d_rect(dest)),
            1.0,
            D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
            None,
            None,
        );
    }
    Ok(())
}

pub fn dwrite_factory() -> Result<IDWriteFactory> {
    // SAFETY: The return type selects the IID, so the returned pointer has the type of its wrapper.
    Ok(unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? })
}

pub fn text_format(
    dwrite: &IDWriteFactory,
    size: f32,
    weight: DWRITE_FONT_WEIGHT,
) -> Result<IDWriteTextFormat> {
    // SAFETY: The font and locale names are static NUL-terminated strings. `format` is a new format
    // object that holds its own reference.
    unsafe {
        let format = dwrite.CreateTextFormat(
            w!("Segoe UI Variable Text"),
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            w!(""),
        )?;
        format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
        format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        Ok(format)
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

        let mut renderer = DockRenderer::new(hwnd)?;
        let status = SystemStatus::default();
        for edge in DockEdge::ALL {
            let (width, height) = if edge.is_vertical() {
                (160.0, 640.0)
            } else {
                (640.0, 160.0)
            };
            let lp = Some(RectF::new(10.0, 90.0, 80.0, 56.0));
            let rp = Some(RectF::new(470.0, 90.0, 160.0, 56.0));
            let frame = FrameDraw {
                width,
                height,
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
                controls: Controls {
                    start: Some(RectF::new(16.0, 100.0, 32.0, 32.0)),
                    search: Some(RectF::new(52.0, 100.0, 32.0, 32.0)),
                    tray_overflow: Some(RectF::new(478.0, 106.0, 18.0, 22.0)),
                    volume: Some(RectF::new(500.0, 104.0, 26.0, 26.0)),
                    network: Some(RectF::new(528.0, 104.0, 24.0, 26.0)),
                    clock: Some(RectF::new(554.0, 98.0, 56.0, 38.0)),
                    settings: Some(RectF::new(612.0, 106.0, 22.0, 22.0)),
                },
                slots: &[],
                items: &[],
                item_keys: &[],
                item_bitmaps: &[],
                dragged: None,
                tray_gen: 0,
                tray_icons: &[],
                status: &status,
                hovered: Some(HitTarget::StartButton),
                hover_caption: Some(("Start", RectF::new(16.0, 100.0, 32.0, 32.0))),
            };
            renderer.render(&frame)?;
        }
        drop(renderer);
        // SAFETY: The test created this window on its own thread, and the renderer is gone.
        unsafe { DestroyWindow(hwnd)? };
        Ok(())
    }
}
