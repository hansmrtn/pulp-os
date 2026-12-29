// Clock-seeded procedural 480x800 pen-plotter curve art for the sleep screen.
// Pure no_std fixed-point math, zero heap, zero framebuffer (renders directly
// into each StripBuffer window).
use crate::drivers::strip::StripBuffer;
use embedded_graphics::{
    pixelcolor::BinaryColor,
    prelude::*,
    primitives::{Line, PrimitiveStyle},
};

// Quarter-wave sine table in Q12 (0..=4096) for angles 0..=90 deg (65 entries).
const SIN_Q12: [i32; 65] = [
    0, 101, 201, 301, 401, 501, 601, 700, 799, 897, 995, 1092, 1189, 1285, 1380, 1474, 1567, 1660,
    1751, 1842, 1931, 2019, 2106, 2191, 2275, 2358, 2440, 2520, 2598, 2675, 2751, 2824, 2896, 2967,
    3035, 3102, 3166, 3229, 3290, 3349, 3406, 3461, 3513, 3564, 3612, 3659, 3703, 3745, 3784, 3822,
    3857, 3889, 3920, 3948, 3973, 3996, 4017, 4036, 4052, 4065, 4076, 4085, 4091, 4095, 4096,
];

// Fine angle in 0..1024 (linearly interpolated from 256-step quarter-wave LUT).
fn sin_q12(angle: i32) -> i32 {
    let a = angle & 1023;
    let idx = a >> 2;
    let frac = a & 3;
    let s0 = sin256(idx);
    if frac == 0 {
        return s0;
    }
    let s1 = sin256((idx + 1) & 255);
    s0 + (((s1 - s0) * frac) >> 2)
}

fn sin256(a: i32) -> i32 {
    if a <= 64 {
        SIN_Q12[a as usize]
    } else if a <= 128 {
        SIN_Q12[(128 - a) as usize]
    } else if a <= 192 {
        -SIN_Q12[(a - 128) as usize]
    } else {
        -SIN_Q12[(256 - a) as usize]
    }
}

fn cos_q12(angle: i32) -> i32 {
    sin_q12(angle + 256)
}

fn isqrt(n: i32) -> i32 {
    if n <= 0 {
        return 0;
    }
    let mut x = n;
    let mut y = (x + 1) >> 1;
    while y < x {
        x = y;
        y = (x + n / x) >> 1;
    }
    x
}

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        // SplitMix64 avalanche so consecutive seconds produce completely different art.
        let mut z = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        Self(if z == 0 { 1 } else { z })
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn range(&mut self, lo: i32, hi: i32) -> i32 {
        lo + (self.next() % (hi - lo + 1) as u64) as i32
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn draw_seg(
    strip: &mut StripBuffer,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    width: u32,
    wy0: i32,
    wy1: i32,
) {
    let pad = width as i32;
    if (y0 + pad < wy0 && y1 + pad < wy0) || (y0 - pad >= wy1 && y1 - pad >= wy1) {
        return;
    }
    let style = PrimitiveStyle::with_stroke(BinaryColor::On, width);
    let _ = Line::new(Point::new(x0, y0), Point::new(x1, y1))
        .into_styled(style)
        .draw(strip);
}

// 1. 3D perspective torus knot ribbon with depth-weighted 1..3 px strokes.
fn draw_torus_knot(rng: &mut Rng, strip: &mut StripBuffer, wy0: i32, wy1: i32) {
    const KNOTS: [(i32, i32); 6] = [(2, 3), (2, 5), (3, 4), (3, 5), (3, 7), (4, 5)];
    let (p, q) = KNOTS[(rng.next() % KNOTS.len() as u64) as usize];
    let tilt_x = 120 + (rng.next() % 280) as i32;
    let tilt_y = (rng.next() & 1023) as i32;
    let twist = (rng.next() & 1023) as i32;
    let cx_t = cos_q12(tilt_x);
    let sx_t = sin_q12(tilt_x);
    let cy_t = cos_q12(tilt_y);
    let sy_t = sin_q12(tilt_y);

    // Draw 3 parallel strands of the twisted ribbon for sculpted 3D presence.
    const STEPS: i32 = 220;
    for strand in 0..3 {
        let phase = twist + strand * 18;
        let r_minor = 68 + strand * 14;
        let mut prev = (0i32, 0i32, 0i32);
        for i in 0..=STEPS {
            let t = (i * 1024) / STEPS;
            let qt = q * t + phase;
            let pt = p * t;
            let rad = 148 + ((r_minor * cos_q12(qt)) >> 12);
            let x0 = (rad * cos_q12(pt)) >> 12;
            let y0 = (rad * sin_q12(pt)) >> 12;
            let z0 = (r_minor * sin_q12(qt)) >> 12;

            // Rotate around Y then X for 3D orientation.
            let x1 = (x0 * cy_t + z0 * sy_t) >> 12;
            let z1 = (-x0 * sy_t + z0 * cy_t) >> 12;
            let y2 = (y0 * cx_t - z1 * sx_t) >> 12;
            let z2 = (y0 * sx_t + z1 * cx_t) >> 12;

            // Perspective projection onto 480x760.
            let persp = 560 + z2;
            let sx = 240 + (x1 * 480) / persp;
            let sy = 385 + (y2 * 640) / persp;
            if i > 0 {
                let w = if strand == 1 {
                    if z2 > 40 {
                        3
                    } else if z2 > -40 {
                        2
                    } else {
                        1
                    }
                } else if z2 > 20 {
                    2
                } else {
                    1
                };
                draw_seg(strip, prev.0, prev.1, sx, sy, w, wy0, wy1);
            }
            prev = (sx, sy, z2);
        }
    }
}

// 2. Layered bold guilloche rosette (nested hypotrochoids + harmonic ring).
fn draw_spirograph(rng: &mut Rng, strip: &mut StripBuffer, wy0: i32, wy1: i32) {
    const PRESETS: [(i32, i32, i32, i32); 6] = [
        (196, 72, 134, 9),
        (204, 64, 152, 8),
        (198, 84, 132, 7),
        (206, 52, 148, 13),
        (194, 60, 142, 10),
        (200, 78, 138, 13),
    ];
    let (big_r, small_r, d0, loops) = PRESETS[(rng.next() % PRESETS.len() as u64) as usize];
    let phase = (rng.next() & 1023) as i32;
    let d = d0 + ((rng.next() % 29) as i32) - 14;
    let diff = big_r - small_r;
    let total = loops * 96;

    // Primary bold 2 px rosette + counter-phase 2 px echo.
    let passes: [(i32, i32, u32); 2] = [(d, phase, 2), (d - 26, phase + 28, 2)];
    for &(d_cur, p_cur, w) in &passes {
        let mut prev = (0i32, 0i32);
        for step in 0..=total {
            let t = (step * 1024) / 96;
            let inner = (diff * t) / small_r;
            let x = 240 + ((diff * cos_q12(t + p_cur) + d_cur * cos_q12(inner)) >> 12);
            let y = 385 + (((diff * sin_q12(t + p_cur) - d_cur * sin_q12(inner)) * 13) >> 15);
            if step > 0 {
                draw_seg(strip, prev.0, prev.1, x, y, w, wy0, wy1);
            }
            prev = (x, y);
        }
    }
}

// 3. Woodcut vortex & dipole streamlines (bold 2 px sweeping strokes + 3 px cores).
fn draw_flow_field(rng: &mut Rng, strip: &mut StripBuffer, wy0: i32, wy1: i32) {
    let n_poles = 3 + (rng.next() % 2) as usize;
    let mut px = [0i32; 4];
    let mut py = [0i32; 4];
    let mut spin = [0i32; 4];
    let mut curl = [false; 4];
    for i in 0..n_poles {
        px[i] = 80 + (rng.next() % 320) as i32;
        py[i] = 110 + (rng.next() % 550) as i32;
        spin[i] = if (rng.next() & 1) == 0 { 1 } else { -1 };
        curl[i] = !rng.next().is_multiple_of(4);
    }

    for gy in 0..8 {
        for gx in 0..5 {
            let mut x = (gx * 96 + 20 + (rng.next() % 56) as i32) << 4;
            let mut y = (gy * 92 + 20 + (rng.next() % 48) as i32) << 4;
            let bold = ((gx + gy) & 1) == 0;
            for step in 0..28 {
                let cx = x >> 4;
                let cy = y >> 4;
                let mut vx = 0i32;
                let mut vy = 0i32;
                for i in 0..n_poles {
                    let dx = cx - px[i];
                    let dy = cy - py[i];
                    let r2 = dx * dx + dy * dy + 600;
                    let w = 240_000 / r2;
                    if curl[i] {
                        vx += (-dy * w * spin[i]) >> 7;
                        vy += (dx * w * spin[i]) >> 7;
                    } else {
                        vx += (dx * w * spin[i]) >> 7;
                        vy += (dy * w * spin[i]) >> 7;
                    }
                }
                let mag = isqrt(vx * vx + vy * vy);
                if mag < 2 {
                    break;
                }
                let nx = x + (vx * 224) / mag;
                let ny = y + (vy * 224) / mag;
                let x1 = nx >> 4;
                let y1 = ny >> 4;
                if !(0..480).contains(&x1) || !(0..768).contains(&y1) {
                    break;
                }
                let w = if !(3..=24).contains(&step) {
                    1
                } else if bold {
                    3
                } else {
                    2
                };
                draw_seg(strip, cx, cy, x1, y1, w, wy0, wy1);
                x = nx;
                y = ny;
            }
        }
    }
}

// 4. Bold perspective topographic ridge waves (occluded 2-3 px crests).
fn draw_ridges(rng: &mut Rng, strip: &mut StripBuffer, wy0: i32, wy1: i32) {
    let f1 = 2 + (rng.next() % 3) as i32;
    let f2 = 5 + (rng.next() % 4) as i32;
    let f3 = 9 + (rng.next() % 5) as i32;
    let p1 = (rng.next() & 1023) as i32;
    let p2 = (rng.next() & 1023) as i32;
    let p3 = (rng.next() & 1023) as i32;
    let ridge_x = 150 + (rng.next() % 180) as i32;

    const SAMPLES: usize = 61;
    let mut horizon = [800i32; SAMPLES];

    // Perspective row spacing: tighter in the distance, wider & bolder in foreground.
    for row in (0..36).rev() {
        let base_y = 80 + row * 12 + (row * row * 7) / 36;
        let w = if row >= 24 {
            3
        } else if row >= 10 {
            2
        } else {
            1
        };
        let mut prev_vis = false;
        let mut prev = (0i32, 0i32);
        for (i, h_slot) in horizon.iter_mut().enumerate() {
            let x = i as i32 * 8;
            let dx = (x - ridge_x).abs();
            let env = (230 - dx).max(0);
            let env2 = (env * env) >> 7;
            let wave = (sin_q12(x * f1 + row * 41 + p1) * 3
                + sin_q12(x * f2 - row * 31 + p2) * 2
                + cos_q12(x * f3 + row * 59 + p3))
                / 6;
            let disp = (((wave + 4096) * env2) >> 15).min(130);
            let y = base_y - disp;
            let vis = y < *h_slot;
            if vis {
                *h_slot = y;
                if prev_vis {
                    draw_seg(strip, prev.0, prev.1, x, y, w, wy0, wy1);
                }
            }
            prev_vis = vis;
            prev = (x, y);
        }
    }
}

// 5. Iterative fractal botanical tree (zero heap, tapering 4 -> 1 px branches).
fn draw_fractal_tree(rng: &mut Rng, strip: &mut StripBuffer, wy0: i32, wy1: i32) {
    let base_x = rng.range(180, 300);
    let base_y = 755;
    let init_len = rng.range(125, 165);
    let init_ang = 768 + rng.range(-24, 24); // ~upward (-90 deg = 768 in 0..1024)
    let spread_l = rng.range(52, 115);
    let spread_r = rng.range(52, 115);
    let decay = rng.range(68, 76); // % length per generation
    let max_depth = rng.range(6, 7);

    // Stack of (x, y, len, angle, depth). Max depth 7 -> <= 16 entries on DFS stack.
    let mut stack = [(0i32, 0i32, 0i32, 0i32, 0i32); 32];
    let mut sp = 1usize;
    stack[0] = (base_x, base_y, init_len, init_ang, max_depth);

    while sp > 0 {
        sp -= 1;
        let (x0, y0, len, ang, depth) = stack[sp];
        let x1 = x0 + ((len * cos_q12(ang)) >> 12);
        let y1 = y0 + ((len * sin_q12(ang)) >> 12);
        let w = match depth {
            6.. => 4,
            4..=5 => 3,
            2..=3 => 2,
            _ => 1,
        };
        draw_seg(strip, x0, y0, x1, y1, w, wy0, wy1);

        if depth > 1 && len >= 10 && sp + 2 <= stack.len() {
            let next_len = (len * decay) / 100;
            let jitter_l = rng.range(-18, 18);
            let jitter_r = rng.range(-18, 18);
            stack[sp] = (x1, y1, next_len, ang - spread_l + jitter_l, depth - 1);
            stack[sp + 1] = (x1, y1, next_len, ang + spread_r + jitter_r, depth - 1);
            sp += 2;
        }
    }
}

// 6. Nested rotating polygon whirl / pursuit spiral (bold architectural op-art).
fn draw_polygon_whirl(rng: &mut Rng, strip: &mut StripBuffer, wy0: i32, wy1: i32) {
    let sides = rng.range(3, 8) as usize;
    let steps = rng.range(26, 40);
    let twist_num = rng.range(7, 16); // fraction / 100 along each edge
    let cx = 240 + rng.range(-25, 25);
    let cy = 385 + rng.range(-30, 30);
    let radius = rng.range(210, 260);
    let base_ang = rng.range(0, 1023);
    let stretch_y = rng.range(115, 145); // % vertical stretch for portrait screen
    let reverse = (rng.next() & 1) == 0;

    let mut vx = [0i32; 8];
    let mut vy = [0i32; 8];
    for i in 0..sides {
        let a = base_ang + (i as i32 * 1024) / sides as i32;
        vx[i] = (cx << 4) + ((radius * cos_q12(a)) >> 8);
        vy[i] = (cy << 4) + (((radius * sin_q12(a)) >> 8) * stretch_y) / 100;
    }

    for k in 0..steps {
        let w = if k < 6 {
            3
        } else if k < 20 {
            2
        } else {
            1
        };
        for i in 0..sides {
            let j = (i + 1) % sides;
            draw_seg(
                strip,
                vx[i] >> 4,
                vy[i] >> 4,
                vx[j] >> 4,
                vy[j] >> 4,
                w,
                wy0,
                wy1,
            );
        }
        let mut nx = [0i32; 8];
        let mut ny = [0i32; 8];
        for i in 0..sides {
            let j = if reverse {
                (i + sides - 1) % sides
            } else {
                (i + 1) % sides
            };
            nx[i] = vx[i] + ((vx[j] - vx[i]) * twist_num) / 100;
            ny[i] = vy[i] + ((vy[j] - vy[i]) * twist_num) / 100;
        }
        vx = nx;
        vy = ny;
    }
}

// 7. 3D chaotic Lorenz strange attractor with random viewing angle & depth strokes.
fn draw_lorenz(rng: &mut Rng, strip: &mut StripBuffer, wy0: i32, wy1: i32) {
    let yaw = rng.range(0, 1023);
    let pitch = rng.range(0, 1023);
    let cy = cos_q12(yaw);
    let sy = sin_q12(yaw);
    let cp = cos_q12(pitch);
    let sp = sin_q12(pitch);
    let scale = rng.range(10, 14);

    // State in Q10 (1.0 = 1024). Classic sigma=10, rho=28, beta=8/3, dt=0.008.
    let mut x = 1024 + rng.range(-400, 400);
    let mut y = 1024 + rng.range(-400, 400);
    let mut z = 20_480 + rng.range(-2000, 2000);
    let mut prev = (0i32, 0i32);
    let mut has_prev = false;

    for step in 0..1400 {
        // dt ~= 1/96 in Q10
        let dx = (10 * (y - x)) / 96;
        let dy = ((x * (28_672 - z)) >> 10) / 96 - y / 96;
        let dz = ((x * y) >> 10) / 96 - (8 * z) / 288;
        x += dx;
        y += dy;
        z += dz;
        if step < 100 {
            continue;
        }
        // Center around (0, 0, 25) and rotate in 3D.
        let xc = x >> 4;
        let yc = y >> 4;
        let zc = (z - 25_600) >> 4;
        let x1 = (xc * cy + zc * sy) >> 12;
        let z1 = (-xc * sy + zc * cy) >> 12;
        let y2 = (yc * cp - z1 * sp) >> 12;
        let z2 = (yc * sp + z1 * cp) >> 12;

        let sx = 240 + (x1 * scale) / 64;
        let sy_p = 385 + (y2 * scale * 5) / 256;
        if has_prev {
            let w = if z2 > 450 {
                3
            } else if z2 > -300 {
                2
            } else {
                1
            };
            draw_seg(strip, prev.0, prev.1, sx, sy_p, w, wy0, wy1);
        }
        prev = (sx, sy_p);
        has_prev = true;
    }
}

pub fn draw(seed: u64, seq: u32, strip: &mut StripBuffer) {
    let win = strip.logical_window();
    let wy0 = win.y as i32;
    let wy1 = (win.y + win.h) as i32;
    let mut rng = Rng::new(seed ^ ((seq as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)));
    match rng.next() % 7 {
        0 => draw_torus_knot(&mut rng, strip, wy0, wy1),
        1 => draw_spirograph(&mut rng, strip, wy0, wy1),
        2 => draw_flow_field(&mut rng, strip, wy0, wy1),
        3 => draw_ridges(&mut rng, strip, wy0, wy1),
        4 => draw_fractal_tree(&mut rng, strip, wy0, wy1),
        5 => draw_polygon_whirl(&mut rng, strip, wy0, wy1),
        _ => draw_lorenz(&mut rng, strip, wy0, wy1),
    }
}
