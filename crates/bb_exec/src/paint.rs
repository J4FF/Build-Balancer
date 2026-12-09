// paint -- the pictures of a fluid live view: what changed, as good as the line carries it
//
//   Painter::paint(picture, budget, now) -> Painted   the pieces that bring the last picture up
//                                                     to this one, in about `budget` bytes
//   Painter::rough()                                  pieces are still owed in full sharpness
//   Painter::again()                                  the other side has nothing: all anew
//   Canvas::put(pieces)                             the other side: pieces into its picture
//   write(&[Patch]) / read(bytes) / open(&patch)    the pieces as they travel
//
// A screen that moves is sent rough and at once, one that rests is sharp.  The picture is
// compared in blocks of 64 x 64 pixels with the one before.  Blocks whose content only went up
// or down (a page that is scrolled) are copied on the other side from where they were, which
// takes no bytes and keeps them sharp.  The others that differ are put together into
// rectangles, and each goes the way that is the smallest for it: lossless, which is text and
// plain surfaces, or as a JPEG, which is photos and films -- and text where the line carries
// less.  How good the JPEGs are is the same for all of them, the best of WAYS that the budget
// holds.  What a rectangle takes is known beforehand from how much its pixels differ from
// their neighbours (looks()), and corrected by what the last ones took.  What went rough and
// has not changed for REST_MS follows sharp, as much of it as the budget has left: changes
// always come first.  Every piece but a copy is complete by itself and says where it lies, so
// the other side only has to put them in place in the order they were made.

use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use plat::sync::{Condvar, Mutex};

use crate::screen::{deflate_rows, inflate_rows, Grab};

/// the side of the blocks two pictures are compared in
const BLOCK: u32 = 64;
/// the most blocks of a rectangle, across and down
const ACROSS: u32 = 8;
const DOWN: u32 = 4;
/// a block that went rough follows sharp once it has not changed for this long (ms)
const REST_MS: u64 = 250;
/// lossless is given up for a rectangle where it takes more than this many bytes a pixel (a
/// photo, a film): JPEG then, of this quality where it is to stay
const LOSSLESS_MAX: f32 = 0.6;
const SHARP: Way = Way { quality: 92, halved: 0, plain: 0.04, detail: 0.046 };
/// what a piece takes besides its pixels, about (bytes)
const HEAD_ABOUT: f32 = 600.0;
/// as many rows have to have moved the same way before anything is looked for there
const SCROLLED: u32 = 48;
/// the threads that pack at most
const THREADS: usize = 4;
/// the largest side a piece may have (reading one)
const SIDE_MAX: u32 = 1 << 15;

/// a JPEG: its quality, how often the picture is halved before, and the bytes a pixel takes --
/// at least, and for each step its neighbours are away from it on average (Looks::detail)
#[derive(Clone, Copy, PartialEq)]
struct Way {
    quality: i32,
    halved: u32,
    plain: f32,
    detail: f32,
}

/// the ways from the best to the smallest
const WAYS: [Way; 7] = [
    Way { quality: 80, halved: 0, plain: 0.014, detail: 0.024 },
    Way { quality: 60, halved: 0, plain: 0.009, detail: 0.018 },
    Way { quality: 40, halved: 0, plain: 0.009, detail: 0.014 },
    Way { quality: 55, halved: 1, plain: 0.004, detail: 0.0055 },
    Way { quality: 35, halved: 1, plain: 0.004, detail: 0.0043 },
    Way { quality: 18, halved: 1, plain: 0.003, detail: 0.003 },
    Way { quality: 40, halved: 2, plain: 0.003, detail: 0.0012 },
];

/// a rectangle of the picture, in its pixels
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// a piece of the picture as it travels
#[derive(Clone)]
pub struct Patch {
    pub at: Rect,
    /// LOSSLESS: rows of B, G, R, PNG's filter "sub", deflated.  JPEG: a file of it.  COPY: what
    /// lay there in the picture before this message, from the row that `data` names (u32) on.
    pub kind: u8,
    /// how often the picture was halved before
    pub halved: u8,
    pub data: Vec<u8>,
}

pub const LOSSLESS: u8 = 0;
pub const JPEG: u8 = 1;
pub const COPY: u8 = 2;

/// x, y, width, height (u16), kind, halved (u8), length (u32), little end first
const HEAD: usize = 14;

/// the pieces one after the other, as a message holds them
pub fn write(patches: &[Patch], out: &mut Vec<u8>) {
    for p in patches {
        for v in [p.at.x, p.at.y, p.at.w, p.at.h] {
            out.extend_from_slice(&(v as u16).to_le_bytes());
        }
        out.extend_from_slice(&[p.kind, p.halved]);
        out.extend_from_slice(&(p.data.len() as u32).to_le_bytes());
        out.extend_from_slice(&p.data);
    }
}

/// how long a piece is in a message
pub fn size(p: &Patch) -> usize {
    HEAD + p.data.len()
}

/// the pieces a message holds (None: it is damaged)
pub fn read(mut b: &[u8]) -> Option<Vec<Patch>> {
    let mut out = Vec::new();
    while !b.is_empty() {
        let head = b.get(..HEAD)?;
        let v = |i: usize| u16::from_le_bytes([head[i], head[i + 1]]) as u32;
        let len = u32::from_le_bytes([head[10], head[11], head[12], head[13]]) as usize;
        let data = b.get(HEAD..HEAD.checked_add(len)?)?;
        out.push(Patch { at: Rect { x: v(0), y: v(2), w: v(4), h: v(6) }, kind: head[8], halved: head[9], data: data.to_vec() });
        b = &b[HEAD + len..];
    }
    Some(out)
}

// ------------------------------------------------------------------ the side that shows it

/// the most pixels a picture has (512 MiB of them: four screens of 8K beside each other)
const PIXELS_MAX: usize = 1 << 27;

/// the picture on the other side: width, height, B, G, R, 255 for each pixel
#[derive(Default)]
pub struct Canvas {
    pub width: u32,
    pub height: u32,
    pub px: Vec<u8>,
}

impl Canvas {
    /// a picture of this size from now on (an unchanged size keeps what is there); None: too
    /// large, or no memory for it -- what is there stays
    pub fn sized(&mut self, width: u32, height: u32) -> Option<()> {
        if width == 0 || height == 0 || width > SIDE_MAX || height > SIDE_MAX {
            return None;
        }
        if (self.width, self.height) != (width, height) {
            let pixels = (width as usize).checked_mul(height as usize).filter(|&n| n <= PIXELS_MAX)?;
            let mut px: Vec<u8> = Vec::new();
            px.try_reserve_exact(pixels * 4).ok()?;
            px.resize(pixels * 4, 0);
            px.iter_mut().skip(3).step_by(4).for_each(|a| *a = 255);
            (self.width, self.height, self.px) = (width, height, px);
        }
        Some(())
    }

    /// Put unpacked pieces (open()) in place; None: one lies outside the picture.  What is
    /// copied is the picture as it was before all of them.
    pub fn put(&mut self, pieces: Vec<(Rect, Piece)>) -> Option<()> {
        let mut ready = Vec::with_capacity(pieces.len());
        for (at, p) in pieces {
            if at.w == 0 || at.h == 0 || at.x + at.w > self.width || at.y + at.h > self.height {
                return None;
            }
            let row = at.w as usize * 4;
            let px = match p {
                Piece::Pixels(px) if px.len() == row * at.h as usize => px,
                Piece::From(y) if y <= self.height - at.h => {
                    let mut px = Vec::with_capacity(row * at.h as usize);
                    for r in y..y + at.h {
                        let from = (r as usize * self.width as usize + at.x as usize) * 4;
                        px.extend_from_slice(&self.px[from..from + row]);
                    }
                    px
                }
                _ => return None,
            };
            ready.push((at, px));
        }
        for (at, px) in ready {
            let row = at.w as usize * 4;
            for (r, from) in px.chunks(row).enumerate() {
                let to = ((at.y as usize + r) * self.width as usize + at.x as usize) * 4;
                self.px[to..to + row].copy_from_slice(from);
            }
        }
        Some(())
    }
}

/// an unpacked piece: its pixels, B, G, R, 255, or the row of the picture it is copied from
pub enum Piece {
    Pixels(Vec<u8>),
    From(u32),
}

/// a piece unpacked, in the size it has in the picture (None: damaged)
pub fn open(p: &Patch) -> Option<Piece> {
    let (w, h) = (p.at.w, p.at.h);
    if w == 0 || h == 0 || p.halved > 3 || w > ACROSS * BLOCK || h > DOWN * BLOCK {
        return None;
    }
    let (sw, sh) = (w.div_ceil(1 << p.halved), h.div_ceil(1 << p.halved));
    let small = match p.kind {
        LOSSLESS => inflate_rows(&p.data, sw, sh)?,
        JPEG => {
            let sf = img_jpeg::decode_fl_max(&p.data, 0, sw, sh).ok().filter(|s| s.w as u32 == sw && s.h as u32 == sh)?;
            let mut px = Vec::with_capacity((sw * sh * 4) as usize);
            for row in sf.px.chunks(sf.stride as usize).take(sh as usize) {
                px.extend_from_slice(row.get(..sw as usize * 4)?);
            }
            px
        }
        COPY => return Some(Piece::From(u32::from_le_bytes(p.data.as_slice().try_into().ok()?))),
        _ => return None,
    };
    Some(Piece::Pixels(if p.halved == 0 { small } else { grown(&small, sw, sh, w, h, p.halved as u32) }))
}

/// a picture made 2^n times as large, each pixel between its neighbours
fn grown(px: &[u8], sw: u32, sh: u32, w: u32, h: u32, n: u32) -> Vec<u8> {
    // where a pixel of the large picture lies in the small one: the pixel before it, the one
    // after it, how far between them (256ths)
    let place = |i: u32, size: u32| -> (usize, usize, u32) {
        let at = (((2 * i + 1) * 128) >> n).saturating_sub(128);
        let a = (at >> 8).min(size - 1);
        (a as usize, (a + 1).min(size - 1) as usize, at & 255)
    };
    let cols: Vec<(usize, usize, u32)> = (0..w).map(|x| place(x, sw)).map(|(a, b, f)| (a * 4, b * 4, f)).collect();
    let row = sw as usize * 4;
    let mut between = alloc::vec![0u32; row];
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        let (a, b, f) = place(y, sh);
        let (ra, rb) = (&px[a * row..(a + 1) * row], &px[b * row..(b + 1) * row]);
        for ((t, &p), &q) in between.iter_mut().zip(ra).zip(rb) {
            *t = p as u32 * (256 - f) + q as u32 * f;
        }
        for &(a, b, f) in &cols {
            let c = |i: usize| ((between[a + i] * (256 - f) + between[b + i] * f + (1 << 15)) >> 16) as u8;
            out.extend_from_slice(&[c(0), c(1), c(2), 255]);
        }
    }
    out
}

// ------------------------------------------------------------------ the side that has the screen

/// what paint() made
#[derive(Default)]
pub struct Painted {
    pub patches: Vec<Patch>,
    /// the picture differs from the last one (false: what is there only got sharper)
    pub changed: bool,
    /// the patches are all of the picture: it needs nothing that was there before
    pub whole: bool,
}

/// what the other side has of the screen
pub struct Painter {
    last: Option<Arc<Grab>>,
    across: u32,
    down: u32,
    /// for each block: when it went rough (0: the other side has it sharp)
    rough: Vec<u64>,
    /// what the last pieces took for each byte they were thought to take: lossless, and for
    /// each of WAYS
    took: f32,
    ways: [f32; WAYS.len()],
}

impl Default for Painter {
    fn default() -> Painter {
        Painter { last: None, across: 0, down: 0, rough: Vec::new(), took: 1.0, ways: [1.0; WAYS.len()] }
    }
}

impl Painter {
    /// the other side has nothing (a piece did not arrive): the next picture goes as a whole
    pub fn again(&mut self) {
        self.last = None;
    }

    /// whether pieces went rough that are still to follow sharp
    pub fn rough(&self) -> bool {
        self.rough.iter().any(|&r| r != 0)
    }

    /// The pieces that bring the other side from the last picture to this one, in about
    /// `budget` bytes, at `now` (ms, more than 0).
    pub fn paint(&mut self, g: Grab, budget: usize, now: u64) -> Painted {
        let g = Arc::new(g);
        let (across, down) = (g.width.div_ceil(BLOCK), g.height.div_ceil(BLOCK));
        let last = self.last.take().filter(|l| l.width == g.width && l.height == g.height);
        let whole = last.is_none();
        if whole {
            (self.across, self.down) = (across, down);
            self.rough = alloc::vec![0; (across * down) as usize];
        }
        let mut differs = alloc::vec![true; (across * down) as usize];
        let mut patches = Vec::new();
        if let Some(l) = &last {
            for by in 0..down {
                for bx in 0..across {
                    differs[(by * across + bx) as usize] = !same(l, &g, block(&g, bx, by, 1, 1), 0);
                }
            }
            patches = self.copies(l, &g, &mut differs);
        }
        self.last = Some(g.clone());
        let changed = !patches.is_empty() || differs.contains(&true);
        let mut left = budget as f32;
        if differs.contains(&true) {
            let rects = rects(&differs, across, down);
            let mut jobs: Vec<Job> = rects.iter().map(|r| block(&g, r.0, r.1, r.2, r.3)).map(|at| Job { at, looks: looks(&g, at), way: None }).collect();
            let mut made = Vec::new();
            // (a second time where the first took far more than it was thought to: a scene of
            // another kind, which is known then)
            for again in [false, true] {
                let way = self.fits(&jobs, left);
                for j in &mut jobs {
                    let lossless = self.lossless(j);
                    let small = lossless <= self.jpeg(j, way) * 1.2;
                    j.way = if small || (way == 0 && lossless <= pixels(&j.at) as f32 * LOSSLESS_MAX) { None } else { Some(WAYS[way]) };
                }
                made = pack_all(&g, &jobs);
                self.learn(&jobs, &made, way);
                let bytes: usize = made.iter().map(size).sum();
                if again || bytes as f32 <= left * 1.6 || self.fits(&jobs, left) <= way {
                    break;
                }
            }
            for (r, p) in rects.iter().zip(&made) {
                left -= size(p) as f32;
                // (what went lossless is as good as it gets)
                self.mark(*r, if p.kind == LOSSLESS { 0 } else { now });
            }
            patches.extend(made);
        }
        // what rests and is rough, as much as still fits -- one piece at least when nothing
        // else is to be sent
        let due: Vec<bool> = self.rough.iter().zip(&differs).map(|(&r, &d)| r != 0 && !d && now.saturating_sub(r) >= REST_MS).collect();
        if due.contains(&true) {
            let mut jobs = Vec::new();
            let mut blocks = Vec::new();
            for r in rects(&due, across, down) {
                let at = block(&g, r.0, r.1, r.2, r.3);
                let mut j = Job { at, looks: looks(&g, at), way: None };
                let lossless = self.lossless(&j);
                let mut about = lossless;
                if lossless > pixels(&at) as f32 * LOSSLESS_MAX {
                    j.way = Some(SHARP);
                    about = guess(&j, &SHARP) * self.ways[0];
                }
                if about > left && (changed || !jobs.is_empty()) {
                    continue;
                }
                left -= about;
                jobs.push(j);
                blocks.push(r);
            }
            patches.extend(pack_all(&g, &jobs));
            for r in blocks {
                self.mark(r, 0);
            }
        }
        Painted { patches, changed, whole }
    }

    /// what went up or down since the last picture: copies of it, and their blocks no longer
    /// differ
    fn copies(&mut self, l: &Grab, g: &Grab, differs: &mut [bool]) -> Vec<Patch> {
        let Some(dy) = scrolled(l, g, differs, self.across, self.down) else { return Vec::new() };
        let mut moved = alloc::vec![false; differs.len()];
        let mut rough = self.rough.clone();
        for by in 0..self.down {
            for bx in 0..self.across {
                let i = (by * self.across + bx) as usize;
                let at = block(g, bx, by, 1, 1);
                let from = at.y as i32 + dy;
                if !differs[i] || from < 0 || from as u32 + at.h > g.height || !same(l, g, at, dy) {
                    continue;
                }
                (moved[i], differs[i]) = (true, false);
                // (as sharp as it was where it comes from; what is rough there has not changed,
                // it only moved: it follows sharp also while the page goes on)
                let (a, b) = (from as u32 / BLOCK, (from as u32 + at.h - 1) / BLOCK);
                rough[i] = (a..=b).map(|y| self.rough[(y * self.across + bx) as usize]).filter(|&r| r != 0).min().unwrap_or(0);
            }
        }
        self.rough = rough;
        rects(&moved, self.across, self.down)
            .into_iter()
            .map(|r| {
                let at = block(g, r.0, r.1, r.2, r.3);
                Patch { at, kind: COPY, halved: 0, data: ((at.y as i32 + dy) as u32).to_le_bytes().to_vec() }
            })
            .collect()
    }

    /// the other side has these blocks rough since `at` (0: sharp)
    fn mark(&mut self, r: (u32, u32, u32, u32), at: u64) {
        for by in r.1..r.1 + r.3 {
            for bx in r.0..r.0 + r.2 {
                self.rough[(by * self.across + bx) as usize] = at;
            }
        }
    }

    /// about how many bytes a piece takes lossless, and as a JPEG of WAYS[way]
    fn lossless(&self, j: &Job) -> f32 {
        guess_lossless(j) * self.took + 100.0
    }

    fn jpeg(&self, j: &Job, way: usize) -> f32 {
        guess(j, &WAYS[way]) * self.ways[way] + HEAD_ABOUT
    }

    /// the best of WAYS with which the pieces take no more than `budget`
    fn fits(&self, jobs: &[Job], budget: f32) -> usize {
        let all = |way: usize| jobs.iter().map(|j| self.lossless(j).min(self.jpeg(j, way))).sum::<f32>();
        (0..WAYS.len()).find(|&w| all(w) <= budget).unwrap_or(WAYS.len() - 1)
    }

    /// What the pieces took beside what was thought: half of it is believed.  The ways next to
    /// this one are off by about as much, and those not used go back to what they are as a
    /// rule: a film that played tells nothing about a page of text.
    fn learn(&mut self, jobs: &[Job], made: &[Patch], way: usize) {
        let (mut plain, mut lossy) = ((0.0, 0.0), (0.0, 0.0));
        for (j, p) in jobs.iter().zip(made) {
            let n = p.data.len() as f32;
            if p.kind == LOSSLESS {
                plain = (plain.0 + n, plain.1 + guess_lossless(j));
            } else {
                lossy = (lossy.0 + (n - HEAD_ABOUT).max(n * 0.2), lossy.1 + guess(j, &WAYS[way]));
            }
        }
        if plain.1 > 2000.0 {
            self.took = self.took * 0.5 + (plain.0 / plain.1).clamp(0.2, 4.0) * 0.5;
        }
        if lossy.1 > 2000.0 {
            let off = (lossy.0 / lossy.1).clamp(0.2, 4.0);
            for (k, t) in self.ways.iter_mut().enumerate() {
                *t = match k.abs_diff(way) {
                    0 => *t * 0.5 + off * 0.5,
                    1 => *t * 0.75 + off * 0.25,
                    _ => *t * 0.95 + 0.05,
                };
            }
        }
    }
}

fn pixels(r: &Rect) -> u32 {
    r.w * r.h
}

/// the rectangle of `nx` x `ny` blocks from (bx, by) on, as far as the picture goes
fn block(g: &Grab, bx: u32, by: u32, nx: u32, ny: u32) -> Rect {
    let (x, y) = (bx * BLOCK, by * BLOCK);
    Rect { x, y, w: (nx * BLOCK).min(g.width - x), h: (ny * BLOCK).min(g.height - y) }
}

/// whether a picture has there what another one of its size has `dy` rows further down
fn same(a: &Grab, b: &Grab, r: Rect, dy: i32) -> bool {
    let (row, n) = (a.width as usize * 4, r.w as usize * 4);
    (r.y..r.y + r.h).all(|y| {
        let (from, at) = ((y as i32 + dy) as usize * row + r.x as usize * 4, y as usize * row + r.x as usize * 4);
        a.px.get(from..from + n) == b.px.get(at..at + n)
    })
}

fn mixed(h: u64, v: u64) -> u64 {
    (h ^ v).wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(29)
}

/// How far what is in the picture now lay further down in the one before (less than 0: further
/// up), when much of what differs only moved: a page that was scrolled.  The rows of each
/// column of blocks, four at a time (one alone is there twice on a screen that shows all at
/// double size), are looked for among those of that column before, and many of those found
/// have to agree.
fn scrolled(a: &Grab, b: &Grab, differs: &[bool], across: u32, down: u32) -> Option<i32> {
    // a row of a block's width as a number; 0: all of one colour, which is everywhere
    let key = |g: &Grab, bx: u32, y: u32| -> u64 {
        let x = (bx * BLOCK) as usize;
        let n = (BLOCK as usize).min(g.width as usize - x) * 4;
        let at = (y as usize * g.width as usize + x) * 4;
        let row = &g.px[at..at + n];
        let mut h = 1u64;
        let mut plain = true;
        for p in row.chunks_exact(8) {
            plain &= p[..4] == p[4..] && p[..4] == row[..4];
            h = mixed(h, u64::from_le_bytes([p[0], p[1], p[2], p[3], p[4], p[5], p[6], p[7]]));
        }
        if plain { 0 } else { h | 1 }
    };
    // the fours of rows from y0 to y1: what they are, and where they begin
    let fours = |g: &Grab, bx: u32, y0: u32, y1: u32| -> Vec<(u64, u32)> {
        let keys: Vec<u64> = (y0..y1).map(|y| key(g, bx, y)).collect();
        keys.windows(4).zip(y0..).filter(|(k, _)| k.iter().any(|&k| k != 0)).map(|(k, y)| (k.iter().fold(1, |h, &k| mixed(h, k)), y)).collect()
    };
    let mut votes = alloc::vec![0u32; b.height as usize * 2];
    let mut rows = 0u32;
    for bx in 0..across {
        let marked = |by: &u32| differs[(by * across + bx) as usize];
        let (Some(first), Some(last)) = ((0..down).find(marked), (0..down).rev().find(marked)) else { continue };
        if first == last {
            continue;
        }
        let (y0, y1) = (first * BLOCK, ((last + 1) * BLOCK).min(b.height));
        let mut before = fours(a, bx, y0, y1);
        before.sort_unstable();
        for (k, y) in fours(b, bx, y0, y1) {
            let i = before.partition_point(|r| r.0 < k);
            // (what is there twice tells nothing)
            let Some(r) = before.get(i).filter(|r| r.0 == k && before.get(i + 1).is_none_or(|n| n.0 != k)) else { continue };
            rows += 1;
            votes[(r.1 + b.height - y) as usize] += 1;
        }
    }
    let (i, &most) = votes.iter().enumerate().filter(|v| v.0 != b.height as usize).max_by_key(|v| v.1)?;
    (most >= SCROLLED && most * 4 >= rows).then_some(i as i32 - b.height as i32)
}

/// the marked blocks as rectangles of them: x, y, across, down
fn rects(mask: &[bool], across: u32, down: u32) -> Vec<(u32, u32, u32, u32)> {
    let mut open: Vec<bool> = mask.to_vec();
    let at = |x: u32, y: u32| (y * across + x) as usize;
    let mut out = Vec::new();
    for y in 0..down {
        for x in 0..across {
            if !open[at(x, y)] {
                continue;
            }
            let nx = (x..across.min(x + ACROSS)).take_while(|&i| open[at(i, y)]).count() as u32;
            let ny = (y..down.min(y + DOWN)).take_while(|&j| (x..x + nx).all(|i| open[at(i, j)])).count() as u32;
            for j in y..y + ny {
                for i in x..x + nx {
                    open[at(i, j)] = false;
                }
            }
            out.push((x, y, nx, ny));
        }
    }
    out
}

/// what a rectangle looks like, as far as it tells how well it packs
#[derive(Clone, Copy)]
struct Looks {
    /// the part of its pixels that are not the one to their left again: little in plain
    /// surfaces and text, nearly all in a photo
    other: f32,
    /// how far a pixel is from the next one and the one below on average (green, 0 to 255)
    detail: f32,
}

/// (every fourth row is looked at)
fn looks(g: &Grab, r: Rect) -> Looks {
    let full = g.width as usize * 4;
    let (mut other, mut sum, mut all) = (0u32, 0u32, 0u32);
    for y in (r.y..r.y + r.h).step_by(4) {
        let at = y as usize * full + r.x as usize * 4;
        let row = &g.px[at..at + r.w as usize * 4];
        // (the last row of the picture has none below it)
        let below = g.px.get(at + full..at + full + row.len()).unwrap_or(row);
        for ((a, b), c) in row.chunks_exact(4).zip(row.chunks_exact(4).skip(1)).zip(below.chunks_exact(4)) {
            other += (a[..3] != b[..3]) as u32;
            sum += a[1].abs_diff(b[1]) as u32 + a[1].abs_diff(c[1]) as u32;
        }
        all += r.w;
    }
    let all = all.max(1) as f32;
    Looks { other: other as f32 / all, detail: sum as f32 / all / 2.0 }
}

/// a piece to pack: lossless (None), or as a JPEG
#[derive(Clone, Copy)]
struct Job {
    at: Rect,
    looks: Looks,
    way: Option<Way>,
}

/// the bytes a piece takes as a rule: lossless, or as a JPEG (measured on text, desktops and
/// photos)
fn guess_lossless(j: &Job) -> f32 {
    pixels(&j.at) as f32 * (0.02 + 1.4 * j.looks.other)
}

fn guess(j: &Job, w: &Way) -> f32 {
    pixels(&j.at) as f32 * (w.plain + w.detail * j.looks.detail)
}

/// the pieces of `jobs`, in their order, packed by a few threads where there are many
fn pack_all(g: &Arc<Grab>, jobs: &[Job]) -> Vec<Patch> {
    let area: u32 = jobs.iter().map(|j| pixels(&j.at)).sum();
    let n = if area < 300_000 { 1 } else { THREADS.min(jobs.len()).min((plat::cpu_count() as usize / 2).max(1)) };
    if n < 2 {
        return jobs.iter().map(|j| pack(g, j)).collect();
    }
    let t = Arc::new(Task { g: g.clone(), jobs: jobs.to_vec(), next: AtomicUsize::new(0), made: Mutex::new(Vec::with_capacity(jobs.len())), ready: Condvar::new() });
    for _ in 1..n {
        let t = t.clone();
        let _ = plat::thread_spawn(0, Box::new(move || t.work()));
    }
    t.work();
    // (what is waited for is the pieces, not the threads: on a machine that builds one may
    // start only when the others have made them all)
    let mut made = t.made.lock();
    while made.len() < jobs.len() {
        made = t.ready.wait(made);
    }
    made.sort_by_key(|m| m.0);
    core::mem::take(&mut *made).into_iter().map(|m| m.1).collect()
}

/// pieces that a few threads pack
struct Task {
    g: Arc<Grab>,
    jobs: Vec<Job>,
    next: AtomicUsize,
    made: Mutex<Vec<(usize, Patch)>>,
    ready: Condvar,
}

impl Task {
    fn work(&self) {
        crate::sys::urgent();
        loop {
            let i = self.next.fetch_add(1, Relaxed);
            let Some(j) = self.jobs.get(i) else { return };
            let p = pack(&self.g, j);
            self.made.lock().push((i, p));
            self.ready.notify_all();
        }
    }
}

fn pack(g: &Grab, j: &Job) -> Patch {
    let at = j.at;
    j.way.and_then(|way| jpeg(g, at, way)).unwrap_or_else(|| Patch { at, kind: LOSSLESS, halved: 0, data: deflate_rows(g, at.x, at.y, at.w, at.h) })
}

fn jpeg(g: &Grab, at: Rect, way: Way) -> Option<Patch> {
    let f = 1u32 << way.halved;
    let (w, h) = (at.w.div_ceil(f), at.h.div_ceil(f));
    let mut sf = gfx::Surface::new(w as i32, h as i32, gfx::FMT_XRGB);
    let (stride, full) = (sf.stride as usize, g.width as usize * 4);
    let from = |x: u32, y: u32| (at.y + y) as usize * full + (at.x + x) as usize * 4;
    for y in 0..h {
        let to = y as usize * stride;
        let row = &mut sf.px[to..to + w as usize * 4];
        if f == 1 {
            row.copy_from_slice(&g.px[from(0, y)..from(0, y) + at.w as usize * 4]);
            continue;
        }
        // (each pixel the mean of f x f, fewer at the edges)
        for (x, p) in row.chunks_exact_mut(4).enumerate() {
            let x = x as u32 * f;
            let (nx, ny) = (f.min(at.w - x), f.min(at.h - y * f));
            let mut sum = [0u32; 3];
            for r in 0..ny {
                let a = from(x, y * f + r);
                for q in g.px[a..a + nx as usize * 4].chunks_exact(4) {
                    for (s, &c) in sum.iter_mut().zip(q) {
                        *s += c as u32;
                    }
                }
            }
            for (c, s) in p.iter_mut().zip(sum) {
                *c = (s / (nx * ny)) as u8;
            }
        }
    }
    // (text keeps its colours at the quality that stays)
    let cfg = img_jpeg::EncCfg { chroma: if way.quality >= SHARP.quality { 444 } else { 420 }, ..Default::default() };
    let data = img_jpeg::encode_ex(&sf, way.quality, Some(&cfg))?;
    Some(Patch { at, kind: JPEG, halved: way.halved as u8, data })
}
