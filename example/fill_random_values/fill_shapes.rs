//! Fills a random `Canvas` and renders it as SVG.
//!
//! Ported from upstream `example/fill_random_values/fill_shapes.rs`. The schema is
//! recursive (`Canvas` holds `Subcanvas`es, which hold a `Canvas`), so the filler's
//! recursion limit is what makes the output finite; the renderer uses the same limit's
//! effect rather than assuming a depth.
//!
//! The output is SVG on stdout, so it can be written to a file and opened:
//!
//! ```sh
//! cargo run --bin fill_shapes > shapes.svg
//! ```

use capnp::message::{Budget, Builder};
use capnp::schema::DynamicStructBuilder;
use fill_random_values::Filler;

capnp::generated_code!(mod shapes_capnp);

/// A sub-rectangle of the viewport being drawn into.
#[derive(Clone, Copy)]
struct Viewport {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

impl Viewport {
    fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    fn upper_left(&self) -> (f64, f64) {
        (self.x - self.width / 2.0, self.y - self.height / 2.0)
    }

    /// Maps normalized coordinates into this viewport's pixel space.
    fn denormalize(&self, x: f64, y: f64) -> (f64, f64) {
        let (left, top) = self.upper_left();
        (left + x * self.width, top + y * self.height)
    }

    /// The sub-viewport a `Subcanvas` occupies.
    fn subview(&self, x: f64, y: f64, width: f64, height: f64) -> Self {
        let (left, top) = self.upper_left();
        Self {
            x: left + x * self.width,
            y: top + y * self.height,
            width: width * self.width,
            height: height * self.height,
        }
    }

    fn diagonal(&self) -> f64 {
        self.width.hypot(self.height)
    }
}

struct SvgBuilder {
    /// Distinguishes clip-path ids: every subcanvas needs its own, and reusing one id
    /// would clip every shape to the first subcanvas's rectangle.
    clip_counter: u32,
}

impl SvgBuilder {
    fn new() -> Self {
        Self { clip_counter: 0 }
    }

    fn write_canvas(
        &mut self,
        out: &mut String,
        view: Viewport,
        canvas: shapes_capnp::canvas::Reader<'_>,
        budget: &mut Budget,
    ) -> capnp::error::Result<()> {
        if !canvas.has_background_color() {
            // A canvas with no background is one the filler did not reach — either the
            // recursion limit or an empty choice list. Drawing nothing is correct.
            return Ok(());
        }
        let background = color_to_svg(canvas.get_background_color(budget)?);
        let (left, top) = view.upper_left();
        out.push_str(&format!(
            "<rect x=\"{left}\" y=\"{top}\" width=\"{}\" height=\"{}\" fill=\"{background}\" />\n",
            view.width, view.height
        ));

        let clip = format!("clip-{}", self.clip_counter);
        self.clip_counter += 1;
        out.push_str(&format!(
            "<defs><clipPath id=\"{clip}\"><rect x=\"{left}\" y=\"{top}\" width=\"{}\" height=\"{}\"/></clipPath></defs>\n",
            view.width, view.height
        ));
        out.push_str(&format!("<g clip-path=\"url(#{clip})\">\n"));

        let lines = canvas.get_lines(budget)?;
        for index in 0..lines.len() {
            let line = lines.get(index, budget)?;
            if !line.has_start() || !line.has_end() {
                continue;
            }
            let start = line.get_start(budget)?;
            let end = line.get_end(budget)?;
            let (x1, y1) = view.denormalize(start.get_x(), start.get_y());
            let (x2, y2) = view.denormalize(end.get_x(), end.get_y());
            let stroke = color_to_svg(line.get_color(budget)?);
            // Thickness is a fraction of the subcanvas's diagonal, which is what makes
            // the same schema render at any size.
            let width = line.get_thickness() * view.diagonal() / 100.0;
            out.push_str(&format!(
                "<line x1=\"{x1}\" y1=\"{y1}\" x2=\"{x2}\" y2=\"{y2}\" stroke=\"{stroke}\" stroke-width=\"{width}\" stroke-linecap=\"round\" clip-path=\"url(#{clip})\"/>\n"
            ));
        }

        let circles = canvas.get_circles(budget)?;
        for index in 0..circles.len() {
            let circle = circles.get(index, budget)?;
            if !circle.has_center() {
                continue;
            }
            let center = circle.get_center(budget)?;
            let (cx, cy) = view.denormalize(center.get_x(), center.get_y());
            let radius = circle.get_radius() * view.diagonal();
            let fill = color_to_svg(circle.get_fill_color(budget)?);
            out.push_str(&format!(
                "<circle cx=\"{cx}\" cy=\"{cy}\" r=\"{radius}\" fill=\"{fill}\" clip-path=\"url(#{clip})\"/>\n"
            ));
        }

        let subcanvases = canvas.get_subcanvases(budget)?;
        for index in 0..subcanvases.len() {
            let sub = subcanvases.get(index, budget)?;
            let center = sub.get_center(budget)?;
            let view = view.subview(
                center.get_x(),
                center.get_y(),
                sub.get_width(),
                sub.get_height(),
            );
            if sub.has_canvas() {
                let inner = sub.get_canvas(budget)?;
                self.write_canvas(out, view, inner, budget)?;
            }
        }
        out.push_str("</g>\n");
        Ok(())
    }

    fn document(
        &mut self,
        canvas: shapes_capnp::canvas::Reader<'_>,
    ) -> capnp::error::Result<String> {
        let mut budget = Budget::new(1 << 20);
        let mut body = String::new();
        self.write_canvas(
            &mut body,
            Viewport::new(256.0, 256.0, 512.0, 512.0),
            canvas,
            &mut budget,
        )?;
        Ok(format!(
            r#"<svg version="1.1" xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512" width="512" height="512">
{body}
</svg>"#
        ))
    }
}

/// A colour as an SVG `rgb(...)` string.
///
/// The three components are data-section reads, which need no budget: only following a
/// pointer does. Keeping the signature free of one states that rather than accepting an
/// argument it would never use.
fn color_to_svg(color: shapes_capnp::color::Reader<'_>) -> String {
    format!(
        "rgb({}, {}, {})",
        color.get_red(),
        color.get_green(),
        color.get_blue()
    )
}

fn main() -> capnp::error::Result<()> {
    let mut message = Builder::new_default();
    let root = shapes_capnp::canvas::Builder::new_root(&mut message)?;

    let dynamic = DynamicStructBuilder::new(root.builder, &shapes_capnp::canvas::CANVAS_SCHEMA);
    let mut filler = Filler::new(rand::rng(), 10);
    // `Builder` dereferences to `Arena`, which is what every write takes.
    filler.fill(&mut message, dynamic)?;

    // Render from the serialized bytes so the SVG reflects what a receiver would read,
    // not what the builder happens to still hold in its arena.
    let bytes = message.to_bytes()?;
    let reader = capnp::message::Reader::new(&bytes)?;
    let mut budget = Budget::new(1 << 20);
    let canvas = shapes_capnp::canvas::Reader::read(&reader, &mut budget)?;
    let svg = SvgBuilder::new().document(canvas)?;
    println!("{svg}");
    Ok(())
}
