//! Ticket #236: a real part (a blade 200 × 80 × 15 mm whose top tapers to a thin edge all round, written in mm like a
//! CAD export) through import sizing, every 3D finish strategy and area, and the simulator: the carved board must be
//! the model, at the model's true size, never cut below it.
use gcarve_core::document::{Document, Material, Op, OpType, Relief, Tool, ToolType};
use gcarve_core::pipeline::regenerate;
use gcarve_core::relief::{guess_unit, rasterize_relief, size_to, Pt3, Triangle};
use gcarve_core::sim::simulate;

fn blade() -> Vec<Triangle> {
    let (a, b, h, n) = (100.0, 40.0, 15.0, 60);
    let z = |x: f64, y: f64| (h * (1.0 - (x / a) * (x / a)) * (1.0 - (y / b) * (y / b))).max(0.0);
    let mut t = Vec::new();
    for i in 0..n {
        for j in 0..n {
            let (x0, x1) = (-a + 2.0 * a * i as f64 / n as f64, -a + 2.0 * a * (i + 1) as f64 / n as f64);
            let (y0, y1) = (-b + 2.0 * b * j as f64 / n as f64, -b + 2.0 * b * (j + 1) as f64 / n as f64);
            let p = |x: f64, y: f64| Pt3 { x, y, z: z(x, y) };
            t.push(Triangle { a: p(x0, y0), b: p(x1, y0), c: p(x1, y1) });
            t.push(Triangle { a: p(x0, y0), b: p(x1, y1), c: p(x0, y1) });
        }
    }
    t
}

fn job(free: bool, way: u8, area: u8) -> (Document, Relief) {
    let tris = blade();
    let mut d = Document::default();
    d.material = Material { w: 24.0, h: 12.0, t: 0.75, ..Default::default() };
    d.sheets = vec![d.material.clone()];
    d.tools = vec![
        Tool { name: "ball".into(), kind: ToolType::BallNose, diameter: 0.25, feed_xy: 100.0, feed_z: 50.0, rpm: 18000, ..Default::default() },
        Tool { name: "flat".into(), kind: ToolType::EndMill, diameter: 0.25, feed_xy: 100.0, feed_z: 50.0, rpm: 18000, ..Default::default() },
    ];
    let mut r = Relief { id: 1, name: "blade".into(), free, ..Default::default() };
    r.unit = guess_unit(&tris, 24.0);
    let u = r.unit;
    assert!(size_to(&tris, &mut r, u));
    (r.x, r.y) = (8.0, 4.0);
    rasterize_relief(&tris, &mut r, 250_000);
    d.reliefs.push(r.clone());
    d.ops.push(Op { kind: OpType::Relief, name: "3D".into(), relief: 1, tool: 0, clear_tool: 1, stepover: 0.1, rough: true, rough_stepdown: 0.2, rough_stepover: 0.4, allowance: 0.02, relief_way: way, relief_area: area, depth: 0.75, ..Default::default() });
    (d, r)
}

#[test]
fn a_model_in_millimetres_comes_in_at_its_true_size() {
    let (_, r) = job(false, 0, 0);
    assert!((r.unit - 1.0 / 25.4).abs() < 1e-12, "read as mm");
    assert!((r.w - 200.0 / 25.4).abs() < 1e-6 && (r.h - 80.0 / 25.4).abs() < 1e-6 && (r.depth - 15.0 / 25.4).abs() < 1e-6, "{} {} {}", r.w, r.h, r.depth);
    // the same part exported in inches (numbers 25.4 times smaller) lands at the same size
    let small: Vec<Triangle> = blade().iter().map(|t| { let s = |p: Pt3| Pt3 { x: p.x / 25.4, y: p.y / 25.4, z: p.z / 25.4 }; Triangle { a: s(t.a), b: s(t.b), c: s(t.c) } }).collect();
    let mut q = Relief { unit: guess_unit(&small, 24.0), ..Default::default() };
    let u = q.unit;
    assert!(size_to(&small, &mut q, u));
    assert!(q.unit == 1.0 && (q.w - r.w).abs() < 1e-6 && (q.depth - r.depth).abs() < 1e-6);
}

#[test]
fn every_3d_strategy_carves_the_model_and_never_below_it() {
    // every combination with RELIEF_E2E_ALL=1 (about 70 s); a spread of them on every run
    let all = std::env::var("RELIEF_E2E_ALL").is_ok();
    for free in [false, true] {
        for way in 0..3u8 {
            for area in 0..3u8 {
                if !all && ![(false, 0, 0), (true, 2, 1), (true, 1, 2)].contains(&(free, way, area)) {
                    continue;
                }
                let (d, r) = job(free, way, area);
                let g = regenerate(&d);
                let what = format!("free {free} way {way} area {area}");
                assert!(!g.paths[0].is_empty(), "{what}: no toolpaths ({:?})", g.warnings);
                let sp: Vec<_> = g.paths[0].iter().map(|tp| (tp, &d.tools[if tp.tool >= 0 { tp.tool as usize } else { 0 }])).collect();
                let hf = simulate(&sp, &d.material, 1_500_000);
                let (mut gouge, mut left, mut n) = (0.0_f64, 0.0_f64, 0);
                // well inside the footprint (a bit radius + a little off the box edge, where a bit not let outside can't reach)
                let inset = 0.2;
                let mut y = r.y + inset;
                while y < r.y + r.h - inset {
                    let mut x = r.x + inset;
                    while x < r.x + r.w - inset {
                        let want = -r.surface_at(x, y);
                        let got = hf.sample(x, y) as f64;
                        gouge = gouge.max(got - want);
                        left = left.max(want - got);
                        n += 1;
                        x += 0.05;
                    }
                    y += 0.05;
                }
                let deepest = hf.depth.iter().cloned().fold(0.0_f32, f32::max) as f64;
                eprintln!("{what}: {n} points, cut too deep by {gouge:.4}, left standing {left:.4}, deepest {deepest:.3}, paths {}", g.paths[0].len());
                assert!(gouge < 0.02, "{what}: cut {gouge} below the model");
                assert!(left < 0.04, "{what}: {left} left uncut on the model");
                assert!(deepest <= d.material.t + 1e-6, "{what}: through the board");
            }
        }
    }
}
