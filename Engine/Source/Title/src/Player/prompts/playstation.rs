use std::collections::HashMap;
use std::f64::consts::{FRAC_1_SQRT_2, TAU};

use leila_core::pad::PadControl;
use leila_formats::gfx::{self, Contour, Edge, Movie, Point, ShapeBody};

use super::{CELL_TWIPS, EmPoint, Glyph, Icons, Refusal, controls, read_icons};

type Twips = [f64; 2];

const CELL_MIDDLE: Twips = [CELL_TWIPS as f64 / 2.0; 2];

const LETTER_IN_DISC: f64 = 0.46;
const CIRCLE: [f64; 2] = [0.715, 0.105];
const TRIANGLE: [f64; 2] = [0.755, 0.12];
const SQUARE: [f64; 2] = [0.62, 0.10];
const CROSS: [f64; 2] = [0.63, 0.12];
const TRIANGLE_HEIGHT: f64 = 0.9;
const TRIANGLE_RAISE: f64 = 0.11;
const STICK_LETTERING: [f64; 2] = [0.71, 0.46];
const TOUCHPAD_TOP: f64 = 1.2;
const TOUCHPAD_BOTTOM: f64 = 1.0;
const TOUCHPAD_HEIGHT: f64 = 0.5;
const TOUCHPAD_BOW: f64 = 0.06;
const OPTIONS_PILL: [f64; 2] = [0.32, 0.544];
const OPTIONS_LINES: [f64; 3] = [0.48, 0.096, 0.08];
const OPTIONS_GAP: f64 = 0.112;
const TAG_HEIGHT: f64 = 1.0 / 0.56;
const TAG_WIDTH: f64 = 1.2;
const TAG_CORNER: f64 = 0.2;
const TAG_LETTERING: [f64; 2] = [0.76, 0.56];
const BUMPER_TAG: f64 = 1.5;
const DPAD_REACH: f64 = 0.45;
const DPAD_WIDTH: f64 = 0.28;
const DPAD_GAP: f64 = 0.05;
const DPAD_PRESSED: [u8; 4] = [0xFF; 4];
const DPAD_IDLE: [u8; 4] = [0x8A, 0x8A, 0x8A, 0xFF];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Symbol {
    Cross,
    Circle,
    Square,
    Triangle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Redraw {
    Face(Symbol),
    Bumper(&'static str),
    Trigger(&'static str),
    Stick(&'static str),
    Touchpad,
    Options,
    Dpad(&'static [PadControl]),
}

fn redraw(controls: &'static [PadControl]) -> Option<Redraw> {
    use PadControl as C;
    let pad = |control: &PadControl| matches!(control, C::Up | C::Down | C::Left | C::Right);
    Some(match controls {
        [C::A] => Redraw::Face(Symbol::Cross),
        [C::B] => Redraw::Face(Symbol::Circle),
        [C::X] => Redraw::Face(Symbol::Square),
        [C::Y] => Redraw::Face(Symbol::Triangle),
        [C::LeftShoulder] => Redraw::Bumper("L1"),
        [C::RightShoulder] => Redraw::Bumper("R1"),
        [C::LeftTrigger] => Redraw::Trigger("L2"),
        [C::RightTrigger] => Redraw::Trigger("R2"),
        [C::LeftStick] => Redraw::Stick("L3"),
        [C::RightStick] => Redraw::Stick("R3"),
        [C::View] => Redraw::Touchpad,
        [C::Menu] => Redraw::Options,
        _ if !controls.is_empty() && controls.iter().all(pad) => Redraw::Dpad(controls),
        _ => return None,
    })
}

fn turning(points: &[Twips]) -> f64 {
    let next = points.iter().cycle().skip(1);
    points
        .iter()
        .zip(next)
        .map(|(a, b)| a[0] * b[1] - b[0] * a[1])
        .sum()
}

fn polygon(points: &[Twips], filled: bool) -> Contour<Twips> {
    let mut points = points.to_vec();
    if (turning(&points) > 0.0) != filled {
        points.reverse();
    }
    let start = points[0];
    Contour {
        start,
        edges: points[1..]
            .iter()
            .chain([&start])
            .map(|&point| Edge::Line(point))
            .collect(),
    }
}

fn circle(middle: Twips, radius: f64, filled: bool) -> Contour<Twips> {
    const CURVES: u32 = 8;
    let step = TAU / f64::from(CURVES) * if filled { 1.0 } else { -1.0 };
    let reach = radius / (step / 2.0).cos();
    let at = |angle: f64, from: f64| {
        [
            middle[0] + from * angle.cos(),
            middle[1] + from * angle.sin(),
        ]
    };
    let start = at(0.0, radius);
    let edges = (1..=CURVES)
        .map(|index| Edge::Curve {
            control: at((f64::from(index) - 0.5) * step, reach),
            to: if index == CURVES {
                start
            } else {
                at(f64::from(index) * step, radius)
            },
        })
        .collect();
    Contour { start, edges }
}

fn triangle_corners(middle: Twips, width: f64) -> [Twips; 3] {
    let height = width * TRIANGLE_HEIGHT;
    let [x, y] = [middle[0], middle[1] - height * TRIANGLE_RAISE];
    [
        [x, y - height / 2.0],
        [x + width / 2.0, y + height / 2.0],
        [x - width / 2.0, y + height / 2.0],
    ]
}

fn inset(corners: [Twips; 3], by: f64) -> [Twips; 3] {
    let length = |a: Twips, b: Twips| (a[0] - b[0]).hypot(a[1] - b[1]);
    let [a, b, c] = corners;
    let sides = [length(b, c), length(c, a), length(a, b)];
    let perimeter: f64 = sides.iter().sum();
    let centre = [0, 1].map(|axis| {
        sides
            .iter()
            .zip(corners)
            .map(|(side, corner)| side * corner[axis])
            .sum::<f64>()
            / perimeter
    });
    let inradius = turning(&corners).abs() / perimeter;
    let scale = (inradius - by) / inradius;
    corners.map(|corner| [0, 1].map(|axis| centre[axis] + (corner[axis] - centre[axis]) * scale))
}

fn symbol(symbol: Symbol, middle: Twips, disc: f64) -> Vec<Contour<Twips>> {
    let [size, stroke] = match symbol {
        Symbol::Cross => CROSS,
        Symbol::Circle => CIRCLE,
        Symbol::Square => SQUARE,
        Symbol::Triangle => TRIANGLE,
    }
    .map(|share| share * disc);
    let [x, y] = middle;
    match symbol {
        Symbol::Cross => {
            let half = stroke / 2.0;
            let reach = size * FRAC_1_SQRT_2 - half;
            let plus = [
                [half, reach],
                [half, half],
                [reach, half],
                [reach, -half],
                [half, -half],
                [half, -reach],
                [-half, -reach],
                [-half, -half],
                [-reach, -half],
                [-reach, half],
                [-half, half],
                [-half, reach],
            ];
            let turned =
                plus.map(|[u, v]| [x + (u - v) * FRAC_1_SQRT_2, y + (u + v) * FRAC_1_SQRT_2]);
            vec![polygon(&turned, true)]
        }
        Symbol::Circle => {
            let radius = size / 2.0;
            vec![
                circle(middle, radius, true),
                circle(middle, radius - stroke, false),
            ]
        }
        Symbol::Square => {
            let square = |half: f64| {
                [
                    [x - half, y - half],
                    [x + half, y - half],
                    [x + half, y + half],
                    [x - half, y + half],
                ]
            };
            vec![
                polygon(&square(size / 2.0), true),
                polygon(&square(size / 2.0 - stroke), false),
            ]
        }
        Symbol::Triangle => {
            let corners = triangle_corners(middle, size);
            vec![
                polygon(&corners, true),
                polygon(&inset(corners, stroke), false),
            ]
        }
    }
}

fn touchpad(middle: Twips, frame: f64) -> Contour<Twips> {
    touchpad_grown(middle, frame, 0.0)
}

fn touchpad_grown(middle: Twips, frame: f64, grow: f64) -> Contour<Twips> {
    let [x, y] = middle;
    let (top, bottom) = (
        y - frame * TOUCHPAD_HEIGHT / 2.0 - grow,
        y + frame * TOUCHPAD_HEIGHT / 2.0 + grow,
    );
    let (wide, narrow) = (
        frame * TOUCHPAD_TOP / 2.0 + grow,
        frame * TOUCHPAD_BOTTOM / 2.0 + grow,
    );
    let start = [x - wide, top];
    Contour {
        start,
        edges: vec![
            Edge::Line([x + wide, top]),
            Edge::Line([x + narrow, bottom]),
            Edge::Curve {
                control: [x, bottom + 2.0 * frame * TOUCHPAD_BOW],
                to: [x - narrow, bottom],
            },
            Edge::Line(start),
        ],
    }
}

fn reversed(contour: &Contour<Twips>) -> Contour<Twips> {
    let mut points = vec![contour.start];
    points.extend(contour.edges.iter().map(|edge| match *edge {
        Edge::Line(to) | Edge::Curve { to, .. } => to,
    }));
    let edges = contour
        .edges
        .iter()
        .enumerate()
        .rev()
        .map(|(index, edge)| match *edge {
            Edge::Line(_) => Edge::Line(points[index]),
            Edge::Curve { control, .. } => Edge::Curve {
                control,
                to: points[index],
            },
        })
        .collect();
    Contour {
        start: *points.last().unwrap_or(&contour.start),
        edges,
    }
}

fn ring(outline: Contour<Twips>, shrunk: &Contour<Twips>) -> Vec<Contour<Twips>> {
    vec![outline, reversed(shrunk)]
}

const TAG_RING: f64 = 0.09;
const TOUCHPAD_RING: f64 = 0.06;

fn rounded_box(middle: Twips, half: [f64; 2], radius: f64) -> Contour<Twips> {
    let [x, y] = middle;
    let (left, right, top, bottom) = (x - half[0], x + half[0], y - half[1], y + half[1]);
    let corner = |control: Twips, to: Twips| Edge::Curve { control, to };
    let start = [left + radius, top];
    Contour {
        start,
        edges: vec![
            Edge::Line([right - radius, top]),
            corner([right, top], [right, top + radius]),
            Edge::Line([right, bottom - radius]),
            corner([right, bottom], [right - radius, bottom]),
            Edge::Line([left + radius, bottom]),
            corner([left, bottom], [left, bottom - radius]),
            Edge::Line([left, top + radius]),
            corner([left, top], start),
        ],
    }
}

fn options(middle: Twips, frame: f64) -> Vec<Contour<Twips>> {
    let [x, y] = middle;
    let [pill_width, pill_height] = OPTIONS_PILL.map(|share| share * frame);
    let [width, thickness, gap] = OPTIONS_LINES.map(|share| share * frame);
    let lines = 3.0 * thickness + 2.0 * gap;
    let top = y - (lines + OPTIONS_GAP * frame + pill_height) / 2.0;
    let mut contours: Vec<Contour<Twips>> = (0..3)
        .map(|index| {
            let upper = top + f64::from(index) * (thickness + gap);
            polygon(
                &[
                    [x - width / 2.0, upper],
                    [x + width / 2.0, upper],
                    [x + width / 2.0, upper + thickness],
                    [x - width / 2.0, upper + thickness],
                ],
                true,
            )
        })
        .collect();
    let pill_middle = [x, top + lines + OPTIONS_GAP * frame + pill_height / 2.0];
    contours.push(rounded_box(
        pill_middle,
        [pill_width / 2.0, pill_height / 2.0],
        pill_width / 2.0,
    ));
    contours
}

fn arrow(middle: Twips, frame: f64, direction: PadControl) -> Contour<Twips> {
    let (reach, half, gap) = (
        DPAD_REACH * frame,
        DPAD_WIDTH * frame / 2.0,
        DPAD_GAP * frame,
    );
    let up = [
        [-half, -reach],
        [half, -reach],
        [half, -gap - half],
        [0.0, -gap],
        [-half, -gap - half],
    ];
    let turn = |[u, v]: Twips| -> Twips {
        match direction {
            PadControl::Right => [-v, u],
            PadControl::Down => [-u, -v],
            PadControl::Left => [v, -u],
            _ => [u, v],
        }
    };
    let points = up.map(|point| {
        let [u, v] = turn(point);
        [middle[0] + u, middle[1] + v]
    });
    polygon(&points, true)
}

type Room = [f64; 4];

fn middle([left, top, right, bottom]: Room) -> Twips {
    [(left + right) / 2.0, (top + bottom) / 2.0]
}

fn set(text: &str, glyphs: &HashMap<char, Glyph>) -> Option<(Vec<Vec<Contour<EmPoint>>>, Room)> {
    let mut pen = 0.0;
    let mut characters = Vec::new();
    for character in text.chars() {
        let glyph = glyphs.get(&character)?;
        let place = |[x, y]: EmPoint| [x + pen, -y];
        characters.push(
            glyph
                .contours
                .iter()
                .map(|contour| contour.map(place))
                .collect::<Vec<_>>(),
        );
        pen += glyph.advance_ems;
    }
    let room = characters.iter().flatten().flat_map(Contour::points).fold(
        [f64::MAX, f64::MAX, f64::MIN, f64::MIN],
        |[l, t, r, b], [x, y]| [l.min(x), t.min(y), r.max(x), b.max(y)],
    );
    (room[2] > room[0] && room[3] > room[1]).then_some((characters, room))
}

fn lettering(
    text: &str,
    glyphs: &HashMap<char, Glyph>,
    room: Room,
) -> Option<Vec<Vec<Contour<Twips>>>> {
    let (characters, own) = set(text, glyphs)?;
    let scale =
        ((room[2] - room[0]) / (own[2] - own[0])).min((room[3] - room[1]) / (own[3] - own[1]));
    let (to, from) = (middle(room), middle(own));
    let place = |[x, y]: EmPoint| [to[0] + (x - from[0]) * scale, to[1] + (y - from[1]) * scale];
    Some(
        characters
            .iter()
            .map(|contours| contours.iter().map(|contour| contour.map(place)).collect())
            .collect(),
    )
}

#[expect(clippy::cast_possible_truncation, reason = "a position near one icon")]
fn rounded(contours: &[Contour<Twips>]) -> Vec<Contour> {
    contours
        .iter()
        .map(|contour| {
            contour.map(|[x, y]| Point {
                x: x.round() as i32,
                y: y.round() as i32,
            })
        })
        .collect()
}

fn tag(frame: Room, letters: f64, scale: f64) -> (Contour<Twips>, Room, Contour<Twips>) {
    let height = (letters * TAG_HEIGHT).min(frame[3] - frame[1]);
    let width = (height * TAG_WIDTH).min(frame[2] - frame[0]);
    let [width, height] = [width * scale, height * scale];
    let [x, y] = middle(frame);
    let corner = height * TAG_CORNER;
    let box_ = rounded_box([x, y], [width / 2.0, height / 2.0], corner);
    let band = height * TAG_RING;
    let shrunk = rounded_box(
        [x, y],
        [width / 2.0 - band, height / 2.0 - band],
        (corner - band).max(0.0),
    );
    let [w, h] = [
        width * TAG_LETTERING[0] / 2.0,
        height * TAG_LETTERING[1] / 2.0,
    ];
    (box_, [x - w, y - h, x + w, y + h], shrunk)
}

fn lightness([r, g, b, _]: [u8; 4]) -> f64 {
    0.2126 * f64::from(r) + 0.7152 * f64::from(g) + 0.0722 * f64::from(b)
}

fn to_read_on(letters: [u8; 4], colours: &[[u8; 4]]) -> [u8; 4] {
    let apart = |colour: [u8; 4]| (lightness(colour) - lightness(letters)).abs();
    colours
        .iter()
        .copied()
        .max_by(|a, b| apart(*a).total_cmp(&apart(*b)))
        .unwrap_or(letters)
}

fn tag_fill(letters: [u8; 4], colours: &[[u8; 4]]) -> [u8; 4] {
    let fill = to_read_on(letters, colours);
    if (lightness(fill) - lightness(letters)).abs() >= READABLE {
        fill
    } else if lightness(letters) < 128.0 {
        [0xFF; 4]
    } else {
        [0, 0, 0, 0xFF]
    }
}

const READABLE: f64 = 96.0;

fn look(movie: &Movie, shape: u16) -> Option<(Room, [u8; 4])> {
    let look = movie.shape_look(shape)?;
    let room = [look.low.x, look.low.y, look.high.x, look.high.y].map(f64::from);
    (room[2] > room[0] && room[3] > room[1]).then_some((room, look.rgba?))
}

fn redrawn(
    movie: &Movie,
    redraw: Redraw,
    shapes: &[u16],
    glyphs: &HashMap<char, Glyph>,
    stick_disc: Option<f64>,
) -> Option<Vec<ShapeBody>> {
    let [back, .., front] = *shapes else {
        return None;
    };
    let (frame, frame_rgba) = look(movie, back)?;
    let (room, rgba) = look(movie, front)?;
    let drawn = |contours: &[Contour<Twips>]| gfx::shape(front, rgba, &rounded(contours));
    let disc = (room[3] - room[1]) / LETTER_IN_DISC;
    let across = (frame[2] - frame[0]).min(frame[3] - frame[1]);
    let between = || {
        shapes[1..shapes.len() - 1]
            .iter()
            .map(|&shape| gfx::shape(shape, rgba, &[]))
    };
    Some(match redraw {
        Redraw::Face(face) => vec![drawn(&symbol(face, middle(frame), disc))?],
        Redraw::Stick(text) => {
            let [x, y] = CELL_MIDDLE;
            let disc = stick_disc.unwrap_or(across);
            let [width, height] = STICK_LETTERING.map(|share| share * disc / 2.0);
            let room = [x - width, y - height, x + width, y + height];
            let mut bodies = vec![
                gfx::shape(
                    back,
                    frame_rgba,
                    &rounded(&[circle([x, y], disc / 2.0, true)]),
                )?,
                drawn(&lettering(text, glyphs, room)?.concat())?,
            ];
            bodies.extend(between().collect::<Option<Vec<_>>>()?);
            bodies
        }
        Redraw::Touchpad => {
            let silhouette = touchpad(middle(frame), across);
            let shrunk = touchpad_grown(middle(frame), across, -across * TOUCHPAD_RING);
            let outline = ring(silhouette.clone(), &shrunk);
            let mut bodies = vec![gfx::shape(back, frame_rgba, &rounded(&[silhouette]))?];
            bodies.extend(between().collect::<Option<Vec<_>>>()?);
            bodies.push(gfx::shape(front, rgba, &rounded(&outline))?);
            bodies
        }
        Redraw::Options => {
            let button = options(middle(frame), across);
            let mut bodies = vec![gfx::shape(back, frame_rgba, &rounded(&button))?];
            bodies.extend(between().collect::<Option<Vec<_>>>()?);
            bodies.push(gfx::shape(front, rgba, &[])?);
            bodies
        }
        Redraw::Dpad(pressed) => {
            let directions = [
                PadControl::Up,
                PadControl::Right,
                PadControl::Down,
                PadControl::Left,
            ];
            let arrows = |on: bool| -> Vec<Contour<Twips>> {
                directions
                    .into_iter()
                    .filter(|direction| pressed.contains(direction) == on)
                    .map(|direction| arrow(CELL_MIDDLE, f64::from(CELL_TWIPS), direction))
                    .collect()
            };
            let mut bodies = vec![gfx::shape(back, DPAD_IDLE, &rounded(&arrows(false)))?];
            bodies.extend(between().collect::<Option<Vec<_>>>()?);
            bodies.push(gfx::shape(front, DPAD_PRESSED, &rounded(&arrows(true)))?);
            bodies
        }
        Redraw::Bumper(text) => {
            let (tag, room, shrunk) = tag(frame, room[3] - room[1], BUMPER_TAG);
            let outline = ring(tag.clone(), &shrunk);
            let mut bodies = vec![
                gfx::shape(back, frame_rgba, &rounded(&[tag]))?,
                drawn(&lettering(text, glyphs, room)?.concat())?,
            ];
            let mut spare = shapes[1..shapes.len() - 1].iter();
            if let Some(&shape) = spare.next() {
                bodies.push(gfx::shape(shape, rgba, &rounded(&outline))?);
            }
            bodies.extend(spare.map(|&shape| gfx::shape(shape, rgba, &[])).collect::<Option<Vec<_>>>()?);
            bodies
        }
        Redraw::Trigger(text) => {
            let [.., _, next, _] = *shapes else {
                return None;
            };
            let (other, other_rgba) = look(movie, next)?;
            let mut pair = [(next, other, other_rgba), (front, room, rgba)];
            pair.sort_by(|a, b| middle(a.1)[0].total_cmp(&middle(b.1)[0]));
            let letters = other[3].max(room[3]) - other[1].min(room[1]);
            let (tag, room, shrunk) = tag(frame, letters, 1.0);
            let [first, second] = <[_; 2]>::try_from(lettering(text, glyphs, room)?).ok()?;
            let [(left, _, left_rgba), (right, _, right_rgba)] = pair;
            let rest = &shapes[1..shapes.len() - 2];
            let mut bodies = match rest.first() {
                Some(&body) => {
                    let body_rgba = look(movie, body).map_or(frame_rgba, |(_, rgba)| rgba);
                    let fill = tag_fill(left_rgba, &[body_rgba, frame_rgba]);
                    let edge = if fill == frame_rgba { body_rgba } else { frame_rgba };
                    vec![
                        gfx::shape(back, edge, &rounded(&[tag]))?,
                        gfx::shape(body, fill, &rounded(&[shrunk]))?,
                    ]
                }
                None => vec![gfx::shape(
                    back,
                    tag_fill(left_rgba, &[frame_rgba]),
                    &rounded(&[tag]),
                )?],
            };
            bodies.push(gfx::shape(left, left_rgba, &rounded(&first))?);
            bodies.push(gfx::shape(right, right_rgba, &rounded(&second))?);
            bodies.extend(
                rest.iter()
                    .skip(1)
                    .map(|&shape| gfx::shape(shape, rgba, &[]))
                    .collect::<Option<Vec<_>>>()?,
            );
            bodies
        }
    })
}

#[cfg_attr(
    not(any(windows, test)),
    expect(dead_code, reason = "only the Windows hook draws the symbols")
)]
pub(crate) fn playstation(
    movie: &[u8],
    glyph: &dyn Fn(char) -> Option<Glyph>,
) -> Result<Vec<u8>, Refusal> {
    let Icons { movie, icons } = read_icons(movie)?;
    let glyphs: HashMap<char, Glyph> = "LR123"
        .chars()
        .filter_map(|character| Some((character, glyph(character)?)))
        .collect();
    let stick_disc = icons
        .iter()
        .find(|(number, _)| {
            controls(*number).is_some_and(|controls| {
                controls.len() == 4 && controls.contains(&PadControl::LeftStickUp)
            })
        })
        .and_then(|(_, shapes)| look(&movie, *shapes.first()?))
        .map(|(room, _)| (room[2] - room[0]).min(room[3] - room[1]));
    let bodies: Vec<ShapeBody> = icons
        .iter()
        .filter_map(|(number, shapes)| {
            let redraw = redraw(controls(*number)?)?;
            let colour = |shape: Option<&u16>| shape.and_then(|&shape| look(&movie, shape)).map(|(_, rgba)| rgba);
            tracing::info!(
                icon = number,
                ?redraw,
                shapes = shapes.len(),
                back = ?colour(shapes.first()),
                front = ?colour(shapes.last()),
                "prompts: PlayStation icon"
            );
            redrawn(&movie, redraw, shapes, &glyphs, stick_disc)
        })
        .flatten()
        .collect();
    if bodies.is_empty() {
        return Err(Refusal::NothingDrawn);
    }
    movie.replace_shapes(&bodies).ok_or(Refusal::Unreadable)
}

#[cfg(test)]
mod tests {
    use leila_core::pad::PadControl;
    use leila_formats::gfx::{self, Contour, Edge, Movie, Point, ShapeLook};

    use super::super::fixtures::{icon_movie, known_icons};
    use super::super::{Glyph, ICONS, Refusal, controls};
    use super::{
        Redraw, Symbol, Twips, arrow, inset, options, playstation, polygon, redraw, ring,
        rounded, rounded_box, symbol, tag_fill, touchpad, triangle_corners, turning,
    };

    const WHITE: [u8; 4] = [0xFF; 4];
    const LETTERS: [u8; 4] = [10, 20, 30, 0xFF];

    fn solid(id: u16, rgba: [u8; 4], [left, top, right, bottom]: [i32; 4]) -> gfx::ShapeBody {
        let point = |x, y| Point { x, y };
        let rectangle = Contour {
            start: point(left, top),
            edges: [
                point(right, top),
                point(right, bottom),
                point(left, bottom),
                point(left, top),
            ]
            .map(Edge::Line)
            .to_vec(),
        };
        gfx::shape(id, rgba, &[rectangle]).unwrap()
    }

    fn number_of(wanted: PadControl) -> u16 {
        let (number, _) = known_icons()
            .into_iter()
            .find(|&(number, _)| controls(number) == Some(&[wanted][..]))
            .unwrap();
        u16::try_from(number).unwrap()
    }

    fn front(wanted: PadControl) -> u16 {
        100 * number_of(wanted) + 2
    }

    fn is_trigger(number: u32) -> bool {
        matches!(
            controls(number),
            Some([PadControl::LeftTrigger | PadControl::RightTrigger])
        )
    }

    fn title_like() -> Vec<u8> {
        let fixture = icon_movie(&known_icons());
        let movie = Movie::parse(&fixture).unwrap();
        let bodies: Vec<_> = known_icons()
            .into_iter()
            .flat_map(|(number, shapes)| {
                let (next, front) = if is_trigger(number) {
                    ([300, 320, 600, 960], [680, 320, 980, 960])
                } else {
                    ([200, 200, 1080, 1080], [440, 320, 840, 960])
                };
                [
                    solid(shapes[0], WHITE, [0, 0, 1280, 1280]),
                    solid(shapes[1], LETTERS, next),
                    solid(shapes[2], LETTERS, front),
                ]
            })
            .collect();
        movie.replace_shapes(&bodies).unwrap()
    }

    fn square(_: char) -> Option<Glyph> {
        Some(Glyph {
            contours: vec![Contour {
                start: [0.0, 0.0],
                edges: [[0.0, 0.5], [0.5, 0.5], [0.5, 0.0], [0.0, 0.0]]
                    .map(Edge::Line)
                    .to_vec(),
            }],
            advance_ems: 0.6,
        })
    }

    fn looks(movie: &[u8]) -> Vec<(u16, Option<ShapeLook>)> {
        let parsed = Movie::parse(movie).unwrap();
        let mut ids: Vec<u16> = parsed.shape_counts().keys().copied().collect();
        ids.sort_unstable();
        ids.into_iter()
            .map(|id| (id, parsed.shape_look(id)))
            .collect()
    }

    fn look(movie: &[u8], id: u16) -> Option<ShapeLook> {
        Movie::parse(movie).unwrap().shape_look(id)
    }

    #[test]
    fn every_redrawn_icon_changes_and_the_sticks_directions_keep_theirs() {
        let original = title_like();

        let redrawn = playstation(&original, &square).unwrap();

        for (number, shapes) in known_icons() {
            let changed = shapes
                .iter()
                .filter(|&&shape| look(&original, shape) != look(&redrawn, shape))
                .count();
            match controls(number).and_then(redraw) {
                Some(_) => assert!(changed > 0, "icon {number}"),
                None => assert_eq!(changed, 0, "icon {number}"),
            }
        }
        assert_eq!(
            look(&redrawn, front(PadControl::A)).unwrap().rgba,
            Some(LETTERS)
        );
    }

    #[test]
    fn a_face_symbol_is_sized_against_the_disc_and_centred_in_the_frame() {
        let redrawn = playstation(&title_like(), &square).unwrap();

        let point = |x, y| Point { x, y };
        for (button, bounds) in [
            (PadControl::A, (point(202, 202), point(1078, 1078))),
            (PadControl::X, (point(209, 209), point(1071, 1071))),
            (PadControl::Y, (point(115, 63), point(1165, 1009))),
        ] {
            let drawn = look(&redrawn, front(button)).unwrap();
            assert_eq!((drawn.low, drawn.high), bounds, "{button:?}");
        }
    }

    fn extent(contours: &[Contour<Twips>]) -> (f64, f64) {
        contours
            .iter()
            .flat_map(Contour::points)
            .fold((f64::MAX, f64::MIN), |(low, high), [_, y]| {
                (low.min(y), high.max(y))
            })
    }

    #[test]
    fn each_symbol_has_its_stroke_and_keeps_its_hole_open() {
        let disc = 1000.0;
        let square = symbol(Symbol::Square, [500.0; 2], disc);
        let (top, _) = extent(&square[1..]);
        assert!((top - (500.0 - 310.0 + 100.0)).abs() < 1e-9);
        let circle = symbol(Symbol::Circle, [500.0; 2], disc);
        assert!((circle[0].start[0] - circle[1].start[0] - 105.0).abs() < 1e-9);
        assert!((circle[0].start[0] - 500.0 - 357.5).abs() < 1e-9);
        let cross = &symbol(Symbol::Cross, [500.0; 2], disc)[0];
        let mut from = cross.start;
        let mut shortest = f64::MAX;
        for edge in &cross.edges {
            let to = edge.points()[1];
            shortest = shortest.min((to[0] - from[0]).hypot(to[1] - from[1]));
            from = to;
        }
        assert!((shortest - 120.0).abs() < 1e-9, "{shortest}");
        for face in [Symbol::Circle, Symbol::Square, Symbol::Triangle] {
            let contours = symbol(face, [500.0; 2], disc);
            let (outer, inner) = (extent(&contours[..1]), extent(&contours[1..]));
            assert!((inner.1 - inner.0) / (outer.1 - outer.0) > 0.35, "{face:?}");
        }
    }

    #[test]
    fn the_touchpad_is_a_wide_short_silhouette_narrower_at_the_bottom() {
        let outline = touchpad([500.0; 2], 1000.0);

        let corners: Vec<Twips> = outline.edges.iter().map(|edge| edge.points()[1]).collect();
        assert_eq!(outline.start, [-100.0, 250.0]);
        assert_eq!(
            corners,
            [
                [1100.0, 250.0],
                [1000.0, 750.0],
                [0.0, 750.0],
                [-100.0, 250.0]
            ]
        );
        assert_eq!(outline.edges[2].points()[0], [500.0, 870.0]);
    }

    #[test]
    fn a_stick_click_reads_its_label_in_a_plain_disc() {
        let click = front(PadControl::LeftStick);
        let original = {
            let movie = title_like();
            let parsed = Movie::parse(&movie).unwrap();
            parsed
                .replace_shapes(&[solid(click - 2, WHITE, [100, 0, 1180, 1280])])
                .unwrap()
        };

        let redrawn = playstation(&original, &square).unwrap();

        let disc = look(&redrawn, click - 2).unwrap();
        let label = look(&redrawn, click).unwrap();
        let point = |x, y| Point { x, y };
        assert_eq!((disc.low, disc.high), (point(0, 0), point(1280, 1280)));
        assert_eq!(disc.rgba, Some(WHITE));
        assert_eq!((label.low.x, label.high.x), (186, 1094));
        assert!((label.low.y + label.high.y - 2 * 640).abs() <= 1);
        let tabs = look(&redrawn, click - 1).unwrap();
        assert_eq!((tabs.low, tabs.high), (point(0, 0), point(0, 0)));
    }

    #[test]
    fn a_shoulder_becomes_a_tag_reading_its_name() {
        let redrawn = playstation(&title_like(), &square).unwrap();
        let bumper = front(PadControl::LeftShoulder);

        let tag = look(&redrawn, bumper - 2).unwrap();
        let label = look(&redrawn, bumper).unwrap();

        assert_eq!((tag.low.x, tag.high.x), (-320, 1600));
        assert_eq!((tag.low.y, tag.high.y), (-217, 1497));
        assert_eq!((tag.rgba, label.rgba), (Some(WHITE), Some(LETTERS)));
        assert!(label.low.x > tag.low.x && label.high.x < tag.high.x);
        assert!((label.low.y + label.high.y - 2 * 640).abs() <= 1);
        let outline = look(&redrawn, bumper - 1).unwrap();
        assert_eq!(outline.rgba, Some(LETTERS));
        assert_eq!((outline.low, outline.high), (tag.low, tag.high));
    }

    fn four_shape_trigger(frame: [u8; 4], body: [u8; 4], letters: [u8; 4]) -> (Vec<u8>, u16) {
        use PadControl as C;
        let mut icons = known_icons();
        let trigger = icons
            .iter_mut()
            .find(|(number, _)| controls(*number) == Some(&[C::LeftTrigger][..]))
            .unwrap();
        let first = trigger.1[0];
        trigger.1 = vec![first, first + 1, first + 2, first + 3];
        let fixture = icon_movie(&icons);
        let bodies: Vec<_> = icons
            .iter()
            .flat_map(|(_, shapes)| {
                let four = shapes.len() == 4;
                let last = shapes.len() - 1;
                shapes.iter().enumerate().map(move |(at, &shape)| match at {
                    0 if four => solid(shape, frame, [0, 0, 1280, 1280]),
                    0 => solid(shape, WHITE, [0, 0, 1280, 1280]),
                    _ if at == last && four => solid(shape, letters, [680, 320, 980, 960]),
                    _ if at == last => solid(shape, LETTERS, [680, 320, 980, 960]),
                    _ if at == last - 1 && four => solid(shape, letters, [300, 320, 600, 960]),
                    _ if four => solid(shape, body, [100, 100, 1180, 1180]),
                    _ => solid(shape, LETTERS, [1100, 200, 1180, 1080]),
                })
            })
            .collect();
        let movie = Movie::parse(&fixture)
            .unwrap()
            .replace_shapes(&bodies)
            .unwrap();
        (movie, first)
    }

    #[test]
    fn a_trigger_drawn_in_four_shapes_keeps_nothing_of_the_xbox_trigger() {
        let (original, first) = four_shape_trigger(WHITE, LETTERS, LETTERS);

        let redrawn = playstation(&original, &square).unwrap();

        let (tag, piece) = (
            look(&redrawn, first).unwrap(),
            look(&redrawn, first + 1).unwrap(),
        );
        assert_eq!((tag.rgba, piece.rgba), (Some(LETTERS), Some(WHITE)));
        assert!(piece.low.x > tag.low.x && piece.high.x < tag.high.x);
        assert!(piece.low.y > tag.low.y && piece.high.y < tag.high.y);
        let (left, right) = (
            look(&redrawn, first + 2).unwrap(),
            look(&redrawn, first + 3).unwrap(),
        );
        assert!(left.high.x < right.low.x);
    }

    #[test]
    fn a_trigger_with_a_black_outline_and_black_letters_is_a_white_tag() {
        const BLACK: [u8; 4] = [0, 0, 0, 0xFF];
        let (original, first) = four_shape_trigger(BLACK, WHITE, BLACK);

        let redrawn = playstation(&original, &square).unwrap();

        let (edge, fill, letter) = (
            look(&redrawn, first).unwrap(),
            look(&redrawn, first + 1).unwrap(),
            look(&redrawn, first + 2).unwrap(),
        );
        assert_eq!(
            (edge.rgba, fill.rgba, letter.rgba),
            (Some(BLACK), Some(WHITE), Some(BLACK))
        );
        assert!(fill.low.x > edge.low.x && fill.high.x < edge.high.x);
        assert!(letter.low.x > fill.low.x && letter.high.y < fill.high.y);
    }

    #[test]
    fn a_tag_is_never_filled_with_its_letters_colour() {
        const BLACK: [u8; 4] = [0, 0, 0, 0xFF];
        assert_eq!(tag_fill(BLACK, &[BLACK]), WHITE);
        assert_eq!(tag_fill(WHITE, &[WHITE]), BLACK);
        assert_eq!(tag_fill(BLACK, &[BLACK, WHITE]), WHITE);
        assert_eq!(tag_fill(LETTERS, &[WHITE]), WHITE);
        let grey = [0xC8, 0xC8, 0xC8, 0xFF];
        assert_eq!(tag_fill(BLACK, &[grey]), grey);
        assert_eq!(tag_fill(WHITE, &[grey]), BLACK);
    }

    #[test]
    fn a_trigger_puts_its_two_characters_on_its_tag() {
        let redrawn = playstation(&title_like(), &square).unwrap();
        let trigger = front(PadControl::LeftTrigger);

        let tag = look(&redrawn, trigger - 2).unwrap();
        let left = look(&redrawn, trigger - 1).unwrap();
        let right = look(&redrawn, trigger).unwrap();

        assert!(tag.low.x <= left.low.x && left.high.x < right.low.x);
        assert!(right.high.x <= tag.high.x);
        for drawn in [left, right] {
            assert!((drawn.low.y + drawn.high.y - 2 * 640).abs() <= 1);
        }
    }

    #[test]
    fn a_trigger_with_no_shape_to_spare_is_a_tag_its_letters_stand_out_on() {
        let redrawn = playstation(&title_like(), &square).unwrap();
        let trigger = front(PadControl::LeftTrigger);

        let tag = look(&redrawn, trigger - 2).unwrap();

        assert_eq!(tag.rgba, Some(WHITE));
    }

    #[test]
    fn the_touchpad_is_outlined_in_the_colour_of_views_lines() {
        let redrawn = playstation(&title_like(), &square).unwrap();
        let view = front(PadControl::View);

        let silhouette = look(&redrawn, view - 2).unwrap();
        let outline = look(&redrawn, view).unwrap();

        assert_eq!((silhouette.rgba, outline.rgba), (Some(WHITE), Some(LETTERS)));
        assert_eq!((outline.low, outline.high), (silhouette.low, silhouette.high));
    }

    fn through(contour: &Contour<Twips>) -> Vec<Twips> {
        std::iter::once(contour.start)
            .chain(contour.edges.iter().map(|edge| match *edge {
                Edge::Line(to) | Edge::Curve { to, .. } => to,
            }))
            .collect()
    }

    #[test]
    fn a_ring_is_the_outline_with_the_shrunk_outline_as_its_hole() {
        let outer = rounded_box([500.0; 2], [200.0, 100.0], 20.0);
        let inner = rounded_box([500.0; 2], [180.0, 80.0], 2.0);
        let band = ring(outer.clone(), &inner);

        assert_eq!(band.len(), 2);
        assert_eq!(band[0], outer);
        let mut back = through(&inner);
        back.reverse();
        assert_eq!(through(&band[1]), back);
        assert!(turning(&through(&band[0])) > 0.0);
        assert!(turning(&through(&band[1])) < 0.0);
    }

    #[test]
    fn menu_becomes_the_options_button_with_no_disc() {
        let redrawn = playstation(&title_like(), &square).unwrap();
        let menu = front(PadControl::Menu);

        let button = look(&redrawn, menu - 2).unwrap();

        assert_eq!(button.rgba, Some(WHITE));
        assert_eq!((button.low.x, button.high.x), (333, 947));
        assert_eq!((button.low.y, button.high.y), (-67, 1347));
        for gone in [menu - 1, menu] {
            let gone = look(&redrawn, gone).unwrap();
            assert_eq!(
                (gone.low, gone.high),
                (Point { x: 0, y: 0 }, Point { x: 0, y: 0 })
            );
        }
        assert_eq!(options([0.0; 2], 1000.0).len(), 4);
    }

    #[test]
    fn the_pad_is_four_arrows_the_pressed_ones_bright() {
        use PadControl as C;
        let redrawn = playstation(&title_like(), &square).unwrap();
        let up = front(C::Up);

        let dim = look(&redrawn, up - 2).unwrap();
        let bright = look(&redrawn, up).unwrap();

        assert_eq!(bright.rgba, Some(WHITE));
        assert_eq!(dim.rgba, Some([0x8A, 0x8A, 0x8A, 0xFF]));
        assert!(bright.high.y < 640);
        assert!(dim.high.y > 640 && dim.low.x < 640 && dim.high.x > 640);
        for direction in [C::Up, C::Right, C::Down, C::Left] {
            let arm = arrow([0.0; 2], 1000.0, direction);
            assert_eq!(arm.edges.len(), 5, "{direction:?}");
            let nearest = arm
                .points()
                .map(|[x, y]| x.hypot(y))
                .fold(f64::MAX, f64::min);
            assert!((nearest - 50.0).abs() < 1e-9, "{direction:?}");
        }
    }

    #[test]
    fn an_icon_whose_letter_is_not_one_colour_keeps_its_picture() {
        let mut gradient = title_like();
        let id = front(PadControl::A);
        let header = ((32u16 << 6) | 0x3F).to_le_bytes();
        let tag = gradient
            .windows(8)
            .position(|bytes| bytes[..2] == header && bytes[6..] == id.to_le_bytes())
            .unwrap();
        let bounds = tag + 8;
        let width = usize::from(gradient[bounds] >> 3);
        let fill = bounds + (5 + 4 * width).div_ceil(8) + 1;
        gradient[fill] = 0x10;
        assert_eq!(look(&gradient, id).unwrap().rgba, None);

        let redrawn = playstation(&gradient, &square).unwrap();

        assert_eq!(look(&redrawn, id), look(&gradient, id));
    }

    #[test]
    fn lettering_without_glyphs_leaves_the_shoulders_alone() {
        let original = title_like();

        let redrawn = playstation(&original, &|_| None).unwrap();

        let bumper = front(PadControl::LeftShoulder);
        let cross = front(PadControl::A);
        assert_eq!(look(&redrawn, bumper), look(&original, bumper));
        assert_ne!(look(&redrawn, cross), look(&original, cross));
    }

    #[test]
    fn a_movie_that_is_not_the_icon_movie_or_has_no_letters_is_refused() {
        assert_eq!(playstation(b"GFX", &square), Err(Refusal::NotIconMovie));
        assert_eq!(
            playstation(&icon_movie(&known_icons()), &square),
            Err(Refusal::NothingDrawn)
        );
    }

    #[test]
    fn every_symbol_is_filled_outside_and_hollow_inside() {
        let corners = |contour: &Contour<Twips>| -> Vec<Twips> {
            std::iter::once(contour.start)
                .chain(contour.edges.iter().map(|edge| edge.points()[1]))
                .collect()
        };
        let mut drawn: Vec<(String, Vec<Contour<Twips>>)> = [
            Symbol::Cross,
            Symbol::Circle,
            Symbol::Square,
            Symbol::Triangle,
        ]
        .into_iter()
        .map(|face| (format!("{face:?}"), symbol(face, [640.0, 640.0], 640.0)))
        .collect();
        drawn.push(("touchpad".to_owned(), vec![touchpad([640.0; 2], 1280.0)]));
        for (name, contours) in &drawn {
            assert!(turning(&corners(&contours[0])) > 0.0, "{name}");
            for hole in &contours[1..] {
                assert!(turning(&corners(hole)) < 0.0, "{name}");
            }
            assert!(gfx::shape(1, WHITE, &rounded(contours)).is_some(), "{name}");
        }
        assert_eq!(symbol(Symbol::Cross, [0.0; 2], 6.0).len(), 1);
    }

    #[test]
    fn every_icon_becomes_a_symbol_a_label_or_keeps_its_picture() {
        use PadControl as C;
        for &(number, controls) in ICONS {
            let expected = match controls {
                [C::A] => Some(Redraw::Face(Symbol::Cross)),
                [C::B] => Some(Redraw::Face(Symbol::Circle)),
                [C::X] => Some(Redraw::Face(Symbol::Square)),
                [C::Y] => Some(Redraw::Face(Symbol::Triangle)),
                [C::LeftShoulder] => Some(Redraw::Bumper("L1")),
                [C::RightShoulder] => Some(Redraw::Bumper("R1")),
                [C::LeftTrigger] => Some(Redraw::Trigger("L2")),
                [C::RightTrigger] => Some(Redraw::Trigger("R2")),
                [C::LeftStick] => Some(Redraw::Stick("L3")),
                [C::RightStick] => Some(Redraw::Stick("R3")),
                [C::View] => Some(Redraw::Touchpad),
                [C::Menu] => Some(Redraw::Options),
                [C::Up | C::Down | C::Left | C::Right, ..] => Some(Redraw::Dpad(controls)),
                _ => None,
            };
            assert_eq!(redraw(controls), expected, "icon {number}");
        }
        let redrawn: Vec<u32> = ICONS
            .iter()
            .filter(|(_, controls)| redraw(controls).is_some())
            .map(|&(number, _)| number)
            .collect();
        let mut expected: Vec<u32> = (4..=11).collect();
        expected.extend([16, 25]);
        expected.extend(30..=39);
        assert_eq!(redrawn, expected);
    }

    #[test]
    fn every_drawn_outline_is_closed_and_stays_in_the_cell() {
        let in_cell = |point: Twips| point.iter().all(|&at| (0.0..=1280.0).contains(&at));
        let outlines: Vec<Vec<Contour<Twips>>> = [
            Symbol::Cross,
            Symbol::Circle,
            Symbol::Square,
            Symbol::Triangle,
        ]
        .into_iter()
        .map(|face| symbol(face, [640.0, 640.0], 640.0))
        .collect();
        for contours in &outlines {
            assert!(contours.iter().flat_map(Contour::points).all(in_cell));
            for contour in rounded(contours) {
                assert_eq!(contour.edges.last().unwrap().points()[1], contour.start);
            }
        }
        let original = title_like();
        let redrawn = playstation(&original, &square).unwrap();
        let mut larger: Vec<u16> = [
            PadControl::View,
            PadControl::Menu,
            PadControl::LeftShoulder,
            PadControl::RightShoulder,
        ]
        .map(|control| front(control) - 2)
        .to_vec();
        larger.push(front(PadControl::View));
        larger.extend([PadControl::LeftShoulder, PadControl::RightShoulder].map(|control| front(control) - 1));
        for ((_, before), (id, after)) in looks(&original).into_iter().zip(looks(&redrawn)) {
            let after = after.unwrap();
            let label = |shoulder| front(shoulder) == id;
            let bumper = label(PadControl::LeftShoulder) || label(PadControl::RightShoulder);
            if Some(after) != before && !larger.contains(&id) && !bumper {
                assert!(after.low.x >= 0 && after.low.y >= 0, "{id}");
                assert!(after.high.x <= 1280 && after.high.y <= 1280, "{id}");
            }
        }
    }

    #[test]
    fn a_movie_with_too_few_icons_is_left_as_it_is() {
        let mut icons = known_icons();
        icons.retain(|&(number, _)| number >= 21);
        icons.truncate(19);

        assert_eq!(
            playstation(&icon_movie(&icons), &square),
            Err(Refusal::NotIconMovie)
        );
    }

    #[test]
    fn the_triangle_is_drawn_in_evenly() {
        let corners = triangle_corners([0.0, 0.0], 600.0);
        let inner = inset(corners, 100.0);

        let distance = |point: Twips, a: Twips, b: Twips| {
            ((b[0] - a[0]) * (a[1] - point[1]) - (a[0] - point[0]) * (b[1] - a[1])).abs()
                / (b[0] - a[0]).hypot(b[1] - a[1])
        };
        for index in 0..3 {
            let (a, b) = (corners[index], corners[(index + 1) % 3]);
            for corner in [inner[index], inner[(index + 1) % 3]] {
                assert!((distance(corner, a, b) - 100.0).abs() < 1e-6);
            }
        }
        let filled = polygon(&corners, true);
        assert_eq!(filled.edges.last().unwrap().points()[1], filled.start);
    }
}
