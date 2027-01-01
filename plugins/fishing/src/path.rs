use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};
use std::time::{Duration, Instant};

use nosvibebot_plugin_api::game::Position;

pub type Spot = (u16, u16);

pub const MAX_LEG: u16 = 12;
pub const PASS_DISTANCE: f32 = 2.5;
const STRAIGHT: u32 = 10;
const DIAGONAL: u32 = 14;
const WALK_RETRY: Duration = Duration::from_millis(900);

pub fn distance(a: Position, b: Position) -> f32 {
    let dx = f32::from(a.x) - f32::from(b.x);
    let dy = f32::from(a.y) - f32::from(b.y);
    (dx * dx + dy * dy).sqrt()
}

pub fn chebyshev(a: Position, b: Position) -> u16 {
    a.x.abs_diff(b.x).max(a.y.abs_diff(b.y))
}

#[derive(Debug, Clone)]
pub struct WalkGrid {
    pub width: u16,
    pub height: u16,
    walkable: Vec<bool>,
}

impl WalkGrid {
    pub fn from_png(bytes: &[u8]) -> Option<Self> {
        let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
        decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut reader = decoder.read_info().ok()?;
        let buf_len = reader.output_buffer_size()?;
        let mut buf = vec![0u8; buf_len];
        let info = reader.next_frame(&mut buf).ok()?;
        let width = u16::try_from(info.width).ok()?;
        let height = u16::try_from(info.height).ok()?;
        let pixel_count = usize::from(width) * usize::from(height);
        let data = &buf[..info.buffer_size()];

        let walkable: Vec<bool> = match info.color_type {
            png::ColorType::GrayscaleAlpha => data.as_chunks::<2>().0.iter().take(pixel_count).map(|px| px[1] > 0).collect(),
            png::ColorType::Rgba => data.as_chunks::<4>().0.iter().take(pixel_count).map(|px| px[3] > 0).collect(),
            png::ColorType::Grayscale => data.iter().take(pixel_count).map(|&v| v > 0).collect(),
            png::ColorType::Rgb => data.as_chunks::<3>().0.iter().take(pixel_count).map(|px| px[0] > 0 || px[1] > 0 || px[2] > 0).collect(),
            _ => return None,
        };
        if walkable.len() != pixel_count {
            return None;
        }
        Some(Self { width, height, walkable })
    }

    pub fn is_walkable(&self, x: u16, y: u16) -> bool {
        if x >= self.width || y >= self.height {
            return false;
        }
        self.walkable[usize::from(y) * usize::from(self.width) + usize::from(x)]
    }

    pub fn nearest_walkable(&self, pos: Position, max_radius: u16) -> Option<Spot> {
        if self.is_walkable(pos.x, pos.y) {
            return Some((pos.x, pos.y));
        }
        for r in 1..=max_radius {
            let ri = i32::from(r);
            let mut best: Option<(u32, Spot)> = None;
            for dy in -ri..=ri {
                for dx in -ri..=ri {
                    if dx.abs().max(dy.abs()) != ri {
                        continue;
                    }
                    let Ok(nx) = u16::try_from(i32::from(pos.x) + dx) else {
                        continue;
                    };
                    let Ok(ny) = u16::try_from(i32::from(pos.y) + dy) else {
                        continue;
                    };
                    if self.is_walkable(nx, ny) {
                        let d2 = (dx * dx + dy * dy) as u32;
                        if best.is_none_or(|(prev, _)| d2 < prev) {
                            best = Some((d2, (nx, ny)));
                        }
                    }
                }
            }
            if let Some((_, spot)) = best {
                return Some(spot);
            }
        }
        None
    }

    pub fn path(&self, from: Spot, to: Spot) -> Option<Vec<Spot>> {
        if !self.is_walkable(to.0, to.1) || from.0 >= self.width || from.1 >= self.height {
            return None;
        }
        let width = usize::from(self.width);
        let index = |(x, y): Spot| usize::from(y) * width + usize::from(x);
        let spot = |index: usize| ((index % width) as u16, (index / width) as u16);
        let estimate = |(x, y): Spot| {
            let (dx, dy) = (u32::from(x.abs_diff(to.0)), u32::from(y.abs_diff(to.1)));
            STRAIGHT * dx.max(dy) + (DIAGONAL - STRAIGHT) * dx.min(dy)
        };

        let cells = width * usize::from(self.height);
        let mut cost = vec![u32::MAX; cells];
        let mut came_from = vec![usize::MAX; cells];
        let mut open = BinaryHeap::new();
        cost[index(from)] = 0;
        open.push(Reverse((estimate(from), Reverse(0), index(from))));

        while let Some(Reverse((_, Reverse(spent), at))) = open.pop() {
            if spent > cost[at] {
                continue;
            }
            let here = spot(at);
            if here == to {
                let mut way = vec![to];
                let mut cur = at;
                while came_from[cur] != usize::MAX {
                    cur = came_from[cur];
                    way.push(spot(cur));
                }
                way.reverse();
                return Some(way);
            }
            for (dx, dy) in [(1, 0), (-1, 0), (0, 1), (0, -1), (1, 1), (1, -1), (-1, 1), (-1, -1)] {
                let Some(next) = self.step(here, dx, dy) else {
                    continue;
                };
                let diagonal = dx != 0 && dy != 0;
                if diagonal && !(self.is_walkable(here.0, next.1) && self.is_walkable(next.0, here.1)) {
                    continue;
                }
                let next_spent = spent + if diagonal { DIAGONAL } else { STRAIGHT };
                let next_at = index(next);
                if next_spent < cost[next_at] {
                    cost[next_at] = next_spent;
                    came_from[next_at] = at;
                    open.push(Reverse((next_spent + estimate(next), Reverse(next_spent), next_at)));
                }
            }
        }
        None
    }

    pub fn way(&self, from: Spot, to: Spot) -> Option<Vec<Spot>> {
        let path = self.path(from, to)?;
        let last = path.len() - 1;
        let mut legs = Vec::new();
        let mut anchor = 0;
        while anchor < last {
            let start = path[anchor];
            let mut next = anchor + 1;
            for (ahead, &cell) in path.iter().enumerate().skip(anchor + 2) {
                if start.0.abs_diff(cell.0).max(start.1.abs_diff(cell.1)) > MAX_LEG {
                    break;
                }
                if self.in_sight(start, cell) {
                    next = ahead;
                }
            }
            legs.push(path[next]);
            anchor = next;
        }
        Some(legs)
    }

    pub fn in_sight(&self, from: Spot, to: Spot) -> bool {
        line(from, to).into_iter().skip(1).all(|(x, y)| self.is_walkable(x, y))
    }

    fn step(&self, here: Spot, dx: i32, dy: i32) -> Option<Spot> {
        let x = u16::try_from(i32::from(here.0) + dx).ok()?;
        let y = u16::try_from(i32::from(here.1) + dy).ok()?;
        self.is_walkable(x, y).then_some((x, y))
    }
}

fn line(from: Spot, to: Spot) -> Vec<Spot> {
    let (mut x, mut y) = (i32::from(from.0), i32::from(from.1));
    let (dx, dy) = (i32::from(to.0) - x, i32::from(to.1) - y);
    let (step_x, step_y) = (dx.signum(), dy.signum());
    let (nx, ny) = (dx.abs(), dy.abs());
    let spot = |x: i32, y: i32| (x as u16, y as u16);
    let mut cells = vec![spot(x, y)];
    let (mut ix, mut iy) = (0, 0);
    while ix < nx || iy < ny {
        let decision = (1 + 2 * ix) * ny - (1 + 2 * iy) * nx;
        if decision == 0 {
            cells.push(spot(x + step_x, y));
            cells.push(spot(x, y + step_y));
            x += step_x;
            y += step_y;
            ix += 1;
            iy += 1;
        } else if decision < 0 {
            x += step_x;
            ix += 1;
        } else {
            y += step_y;
            iy += 1;
        }
        cells.push(spot(x, y));
    }
    cells
}

#[derive(Debug, Default)]
pub struct WalkPlan {
    map_id: u32,
    goal: Option<Position>,
    legs: VecDeque<Position>,
    ordered: Option<(Instant, Position, Position)>,
}

impl WalkPlan {
    pub fn clear(&mut self) {
        self.goal = None;
        self.legs.clear();
        self.ordered = None;
    }

    pub fn next_hop(&mut self, map_id: u32, here: Position, goal: Position, grid: Option<&WalkGrid>) -> Option<Position> {
        if here == goal {
            self.clear();
            return None;
        }

        let mut hop = self.compute_hop(map_id, here, goal, grid);

        if let Some((at, from, to)) = &mut self.ordered
            && *to == hop
        {
            if at.elapsed() < WALK_RETRY {
                return None;
            }
            if *from != here {
                *at = Instant::now();
                *from = here;
                return None;
            }
            self.goal = None;
            self.legs.clear();
            hop = self.compute_hop(map_id, here, goal, grid);
        }

        self.ordered = Some((Instant::now(), here, hop));
        Some(hop)
    }

    fn compute_hop(&mut self, map_id: u32, here: Position, goal: Position, grid: Option<&WalkGrid>) -> Position {
        let Some(grid) = grid else {
            return goal;
        };
        if self.map_id != map_id || self.goal != Some(goal) {
            self.map_id = map_id;
            self.goal = Some(goal);
            self.legs.clear();
            let target = grid.nearest_walkable(goal, 3).unwrap_or((goal.x, goal.y));
            if let Some(legs) = grid.way((here.x, here.y), target) {
                self.legs = legs.into_iter().map(|(x, y)| Position { x, y }).collect();
            }
        }

        while let [next, after, ..] = self.legs.make_contiguous() {
            let (next, after) = (*next, *after);
            if here == next || (distance(here, next) <= PASS_DISTANCE && grid.in_sight((here.x, here.y), (after.x, after.y))) {
                self.legs.pop_front();
            } else {
                break;
            }
        }

        self.legs.front().copied().unwrap_or(goal)
    }
}

pub fn approach_spot_for(target: Position, here: Position, grid: Option<&WalkGrid>) -> Position {
    let Some(grid) = grid else {
        return target;
    };
    let mut best: Option<(f32, Position)> = None;
    for dy in -2i32..=2 {
        for dx in -2i32..=2 {
            if dx == 0 && dy == 0 {
                continue;
            }
            let Ok(x) = u16::try_from(i32::from(target.x) + dx) else {
                continue;
            };
            let Ok(y) = u16::try_from(i32::from(target.y) + dy) else {
                continue;
            };
            if grid.is_walkable(x, y) {
                let candidate = Position { x, y };
                let score = distance(here, candidate) + distance(candidate, target) * 0.25;
                if best.is_none_or(|(prev, _)| score < prev) {
                    best = Some((score, candidate));
                }
            }
        }
    }
    best.map(|(_, pos)| pos).unwrap_or(target)
}
