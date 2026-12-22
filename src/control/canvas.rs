use super::*;
use crate::desktop::CoordinateMapper;

pub(super) fn changes(update: &Update) -> Option<Vec<OverlayShape>> {
    Some(match update {
        Update::SceneDelta { changes, .. } => changes.clone(),
        Update::Ready(Action::Clear) => vec![],
        Update::Ready(Action::Circle { center, radius_px }) => vec![OverlayShape::Circle {
            center: *center,
            radius_px: *radius_px,
        }],
        Update::Ready(Action::Box { bounds }) => vec![OverlayShape::Box { bounds: *bounds }],
        Update::Ready(Action::Arrow { from, to }) => vec![OverlayShape::Arrow {
            from: *from,
            to: *to,
        }],
        Update::Ready(Action::Label { at, text }) => vec![OverlayShape::Label {
            at: *at,
            text: text.clone(),
        }],
        _ => return None,
    })
}

pub(super) fn point(p: NormPoint) -> bool {
    (0.0..=1.0).contains(&p.x) && (0.0..=1.0).contains(&p.y)
}

/// The shapes on the annotation canvas and the rectangle their points refer to.
///
/// A shape's points arrive as fractions of the capture it was drawn on. They
/// are kept as fractions of that capture's whole desktop instead, so a later
/// capture of another monitor, or no capture at all, cannot move a shape.
/// Boxes and radii are desktop pixels already.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Sketch {
    bounds: Option<Rect>,
    shapes: Vec<OverlayShape>,
}

impl Sketch {
    pub fn shapes(&self) -> &[OverlayShape] {
        &self.shapes
    }

    pub fn bounds(&self) -> Option<Rect> {
        self.bounds.filter(|_| !self.shapes.is_empty())
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// These shapes plus `changes`, which were drawn on `frame`.
    pub fn with(
        &self,
        frame: &Observation,
        changes: Vec<OverlayShape>,
    ) -> Result<Self, DesktopError> {
        let bounds = desktop(frame);
        let mut shapes = Vec::with_capacity(self.shapes.len() + changes.len());
        if let Some(old) = self.bounds {
            // After a display change, drop a shape that no display holds any more.
            shapes.extend(
                self.shapes
                    .iter()
                    .filter_map(|shape| rebase(shape.clone(), old, bounds).ok()),
            );
        }
        for shape in changes {
            shapes.push(rebase(shape, frame.bounds, bounds)?);
        }
        Ok(Self {
            bounds: Some(bounds),
            shapes,
        })
    }
}

/// All displays of the capture, or the capture itself when it lists none.
fn desktop(frame: &Observation) -> Rect {
    CoordinateMapper::new(frame.monitors.clone())
        .and_then(|monitors| monitors.bounds(None))
        .ok()
        .filter(|desktop| {
            let b = frame.bounds;
            desktop.contains(b.x, b.y)
                && b.x
                    .checked_add_unsigned(b.width - 1)
                    .zip(b.y.checked_add_unsigned(b.height - 1))
                    .is_some_and(|(right, bottom)| desktop.contains(right, bottom))
        })
        .unwrap_or(frame.bounds)
}

/// The same desktop pixels, as fractions of `to` instead of `from`.
fn rebase(shape: OverlayShape, from: Rect, to: Rect) -> Result<OverlayShape, DesktopError> {
    if from == to {
        return Ok(shape);
    }
    let point = |p: NormPoint| {
        let (x, y) = p.to_pixel(from)?;
        NormPoint::from_pixel(to, x, y)
    };
    Ok(match shape {
        OverlayShape::Circle { center, radius_px } => OverlayShape::Circle {
            center: point(center)?,
            radius_px,
        },
        OverlayShape::Box { .. } => shape,
        OverlayShape::Arrow { from, to } => OverlayShape::Arrow {
            from: point(from)?,
            to: point(to)?,
        },
        OverlayShape::Label { at, text } => OverlayShape::Label {
            at: point(at)?,
            text,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::MonitorInfo;

    fn monitor(id: &str, bounds: Rect, scale_factor: f64) -> MonitorInfo {
        MonitorInfo {
            id: id.into(),
            bounds,
            scale_factor,
            primary: id == "a",
            work_area: None,
        }
    }

    // A 2x laptop at the origin, a 1x screen to its right and one to its left.
    const A: Rect = Rect {
        x: 0,
        y: 0,
        width: 3600,
        height: 2338,
    };
    const B: Rect = Rect {
        x: 3600,
        y: 300,
        width: 1920,
        height: 1080,
    };
    const C: Rect = Rect {
        x: -1920,
        y: 0,
        width: 1920,
        height: 1080,
    };

    fn capture(bounds: Rect) -> Observation {
        Observation {
            observation_id: 1,
            captured_at: tokio::time::Instant::now(),
            bounds,
            frame: std::sync::Arc::new(image::RgbaImage::new(1, 1)),
            monitors: vec![
                monitor("a", A, 2.),
                monitor("b", B, 1.),
                monitor("c", C, 1.),
            ],
            active_window: None,
            pointer: None,
        }
    }

    fn pixel(sketch: &Sketch, index: usize) -> (i32, i32) {
        let OverlayShape::Circle { center, .. } = sketch.shapes()[index] else {
            panic!("circle");
        };
        center.to_pixel(sketch.bounds().unwrap()).unwrap()
    }

    #[test]
    fn a_shape_stays_on_the_monitor_it_was_drawn_on() {
        let center = OverlayShape::Circle {
            center: NormPoint { x: 0.5, y: 0.5 },
            radius_px: 40.,
        };
        let on_b = Sketch::default()
            .with(&capture(B), vec![center.clone()])
            .unwrap();
        let b_center = NormPoint { x: 0.5, y: 0.5 }.to_pixel(B).unwrap();
        assert_eq!(pixel(&on_b, 0), b_center);
        // Drawing again while looking at A keeps the first shape on B.
        let both = on_b.with(&capture(A), vec![center]).unwrap();
        assert_eq!(pixel(&both, 0), b_center);
        assert_eq!(
            pixel(&both, 1),
            NormPoint { x: 0.5, y: 0.5 }.to_pixel(A).unwrap()
        );
        assert_eq!(
            both.bounds(),
            Some(Rect {
                x: -1920,
                y: 0,
                width: 1920 + 3600 + 1920,
                height: 2338,
            })
        );
        assert_eq!(Sketch::default().bounds(), None);
    }

    #[test]
    fn a_capture_without_displays_is_its_own_reference() {
        let mut frame = capture(B);
        frame.monitors.clear();
        let arrow = OverlayShape::Arrow {
            from: NormPoint { x: 0.1, y: 0.2 },
            to: NormPoint { x: 0.9, y: 0.8 },
        };
        let sketch = Sketch::default().with(&frame, vec![arrow.clone()]).unwrap();
        assert_eq!((sketch.bounds(), sketch.shapes()), (Some(B), &[arrow][..]));
    }
}
