//! Shows two pictures for every frame Roblox draws, evenly spaced (`framegen`). Roblox then draws into textures of ours
//! instead of swapchain images; a thread copies the made-up picture into the window as soon as the GPU has finished it, and
//! the frame itself half a frame later. Only that thread touches the swapchain, on a queue of its own where the
//! GPU has one, so that a copy never waits behind Roblox's next frame.

use super::gpu::{self, Gpu, call, gpu};
use super::objects::{Texture, texture};
use super::temporal;
use super::vk::*;
use crate::objc::{Id, release};
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// A finished frame on its way to the window.
struct Job {
    index: usize,
    /// The GPU is done with it at this value of `Gpu`'s timeline.
    value: u64,
    /// There is a made-up picture to show before it.
    made: bool,
}

#[derive(Default)]
struct State {
    jobs: VecDeque<Job>,
    /// Textures Roblox holds or the thread has yet to show.
    busy: Vec<bool>,
    stop: bool,
    /// The window changed: the swapchain has to be made again.
    stale: bool,
}

#[derive(Default)]
pub struct Line {
    state: Mutex<State>,
    wake: Condvar,
}

impl Line {
    /// Hands over a frame Roblox presented (submitted, done at `value`).
    pub fn push(&self, index: usize, value: u64, made: bool) {
        self.state.lock().unwrap().jobs.push_back(Job { index, value, made });
        self.wake.notify_all();
    }

    /// The texture may be drawn into again.
    pub fn free(&self, index: usize) {
        self.state.lock().unwrap().busy[index] = false;
        self.wake.notify_all();
    }
}

pub struct Pacer {
    pub line: Arc<Line>,
    /// Per drawable: where its made-up picture goes.
    pub made: Vec<Id>,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// A drawable-size texture that passes draw into, sample and write to.
pub fn picture(format: u64, w: u32, h: u32) -> Id {
    temporal::drawn_texture(format, w, h)
}

impl Pacer {
    /// Starts showing `drawn` (what Roblox draws into; the caller owns them) in the window of `swapchain`, whose images are `images`.
    pub fn new(swapchain: u64, images: Vec<u64>, drawn: &[Id]) -> Pacer {
        let line = Arc::new(Line { state: Mutex::new(State { busy: vec![false; drawn.len()], ..Default::default() }), ..Default::default() });
        let size = texture(drawn[0]).map_or((1, 1, 80), |t| (t.width, t.height, t.format));
        let made: Vec<Id> = drawn.iter().map(|_| picture(size.2, size.0, size.1)).collect();
        let source = |list: &[Id]| -> Vec<u64> { list.iter().map(|&t| texture(t).map_or(0, |t| t.image)).collect() };
        let window = Window::new(gpu(), swapchain, images, (size.0, size.1));
        let (theirs, ours, of) = (source(drawn), source(&made), line.clone());
        let thread = std::thread::Builder::new().name("frame-pacer".into()).spawn(move || run(window, &of, &theirs, &ours)).ok();
        Pacer { line, made, thread }
    }

    /// A texture for Roblox's next frame; None if none comes free within a second (as Metal does).
    pub fn take(&self) -> Option<usize> {
        let mut s = self.line.state.lock().unwrap();
        let until = Instant::now() + Duration::from_secs(1);
        loop {
            if s.stale {
                return None;
            }
            if let Some(i) = s.busy.iter().position(|b| !b) {
                s.busy[i] = true;
                return Some(i);
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            s = self.line.wake.wait_timeout(s, left).unwrap().0;
        }
    }

    pub fn stale(&self) -> bool {
        self.line.state.lock().unwrap().stale
    }
}

impl Drop for Pacer {
    fn drop(&mut self) {
        self.line.state.lock().unwrap().stop = true;
        self.line.wake.notify_all();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        self.made.iter().for_each(|&t| release(t));
    }
}

/// A copy in flight: its command buffer and the semaphore its swapchain image was acquired with.
struct Slot {
    pool: (u64, usize),
    acquired: u64,
    /// `Window::timeline` when the GPU is done with it.
    value: u64,
}

/// The swapchain, as the pacer's thread uses it.
struct Window {
    swapchain: u64,
    images: Vec<u64>,
    size: (u32, u32),
    slots: Vec<Slot>,
    /// Per image: signalled by its copy, waited on by present.
    rendered: Vec<u64>,
    timeline: u64,
    copies: u64,
    /// Debug: when the last seconds' pictures were presented.
    times: Vec<Instant>,
}

fn semaphore(g: &Gpu, timeline: bool) -> u64 {
    let ty = SemaphoreTypeCreateInfo { semaphore_type: 1, initial_value: 0, ..Default::default() };
    let ci = SemaphoreCreateInfo { p_next: if timeline { gpu::void(&ty) } else { std::ptr::null() }, ..Default::default() };
    let mut s = 0;
    call!(g.f, create_semaphore(g.device, &ci, gpu::null(), &mut s));
    s
}

impl Window {
    fn new(g: &Gpu, swapchain: u64, images: Vec<u64>, size: (u32, u32)) -> Window {
        let slot = |_| Slot { pool: super::encode::take_pool(g), acquired: semaphore(g, false), value: 0 };
        Window { slots: (0..=images.len()).map(slot).collect(), rendered: images.iter().map(|_| semaphore(g, false)).collect(),
                 timeline: semaphore(g, true), swapchain, images, size, copies: 0, times: Vec::new() }
    }

    fn wait(&self, g: &Gpu, value: u64) {
        let wi = SemaphoreWaitInfo { semaphore_count: 1, p_semaphores: &self.timeline, p_values: &value, ..Default::default() };
        call!(g.f, wait_semaphores(g.device, &wi, u64::MAX));
    }

    /// Copies `picture` (complete at `value` of the main timeline) into the next image of the window. Returns which one; None: the window is gone or changed.
    fn copy(&mut self, g: &Gpu, line: &Line, picture: u64, value: u64) -> Option<u32> {
        let slot = self.copies as usize % self.slots.len();
        self.wait(g, self.slots[slot].value);
        let Slot { pool: (pool, cmd), acquired, .. } = self.slots[slot];
        let mut index = 0;
        loop {
            // A hidden window gives no images: look up now and then, the swapchain may have to go.
            match call!(g.f, acquire_next_image_khr(g.device, self.swapchain, 100_000_000, acquired, 0, &mut index)) {
                0 | 1000001003 => break, // VK_SUCCESS, VK_SUBOPTIMAL_KHR
                1 | 2 if !line.state.lock().unwrap().stop => {} // VK_NOT_READY, VK_TIMEOUT
                _ => return None,
            }
        }
        call!(g.f, reset_command_pool(g.device, pool, 0));
        super::encode::begin(g, cmd);
        let image = self.images[index as usize];
        gpu::marks::step(g, cmd, gpu::marks::PACER, || format!("copy {}", self.copies));
        super::encode::image_barrier(g, cmd, image, 1, 0, 1);
        let layers = || ImageSubresourceLayers { aspect_mask: 1, mip_level: 0, base_array_layer: 0, layer_count: 1 };
        let whole = ImageCopy { src_subresource: layers(), src_offset: Offset3D { x: 0, y: 0, z: 0 }, dst_subresource: layers(), dst_offset: Offset3D { x: 0, y: 0, z: 0 },
                                extent: Extent3D { width: self.size.0, height: self.size.1, depth: 1 } };
        call!(g.f, cmd_copy_image(cmd, picture, 1, image, 1, 1, &whole));
        super::encode::image_barrier(g, cmd, image, 1, 1, 1000001002);
        call!(g.f, end_command_buffer(cmd));
        self.copies += 1;
        self.slots[slot].value = self.copies;
        g.submit_paced(cmd, &[(acquired, 0), (g.timeline(), value)], &[(self.rendered[index as usize], 0), (self.timeline, self.copies)]);
        Some(index)
    }

    /// False: the swapchain has to be made again.
    fn present(&mut self, g: &Gpu, index: u32) -> bool {
        let pi = PresentInfoKHR { wait_semaphore_count: 1, p_wait_semaphores: &self.rendered[index as usize], swapchain_count: 1,
                                  p_swapchains: &self.swapchain, p_image_indices: &index, ..Default::default() };
        let r = g.with_paced_queue(|q| call!(g.f, queue_present_khr(q, &pi)));
        crate::overlay::shown();
        if super::objects::debug() {
            self.report();
        }
        r == 0 || r == 1000001003
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        let g = gpu();
        self.wait(g, self.copies);
        // Presents may still wait on these: the queues are idle by the time the swapchain goes (`layer::retire_swapchain`).
        let semaphores: Vec<u64> = self.rendered.iter().copied().chain(self.slots.iter().map(|s| s.acquired)).chain([self.timeline]).collect();
        self.slots.iter().for_each(|s| super::encode::give_pool(g, s.pool));
        g.retire(move |g| {
            g.idle();
            semaphores.iter().for_each(|&s| call!(g.f, destroy_semaphore(g.device, s, gpu::null())));
        });
    }
}

impl Window {
    /// How evenly the pictures follow each other, every 5 s.
    fn report(&mut self) {
        self.times.push(Instant::now());
        if self.times[self.times.len() - 1] - self.times[0] < Duration::from_secs(5) {
            return;
        }
        let mut gaps: Vec<f64> = self.times.windows(2).map(|t| (t[1] - t[0]).as_secs_f64() * 1e3).collect();
        gaps.sort_by(f64::total_cmp);
        let at = |q: f64| gaps[((gaps.len() - 1) as f64 * q) as usize];
        eprintln!("starlight-rt: pacer: {} pictures in 5 s, ms between them: 5% {:.2}, median {:.2}, 95% {:.2}, longest {:.2}", gaps.len(), at(0.05), at(0.5), at(0.95), at(1.0));
        self.times.clear();
    }
}

/// Half the usual time between two frames: the middle one of the last few, so that one hitch does not count.
fn half_frame(recent: &VecDeque<Duration>) -> Duration {
    let mut v: Vec<_> = recent.iter().copied().collect();
    v.sort();
    v.get(v.len() / 2).map_or(Duration::ZERO, |d| (*d / 2).min(Duration::from_millis(25)))
}

fn run(mut window: Window, line: &Line, drawn: &[u64], made: &[u64]) {
    let g = gpu();
    let mut recent: VecDeque<Duration> = VecDeque::new();
    let mut last: Option<Instant> = None;
    loop {
        let (job, next) = {
            let mut s = line.state.lock().unwrap();
            loop {
                if s.stop {
                    return;
                }
                if let Some(j) = s.jobs.pop_front() {
                    break (j, s.jobs.front().map(|j| j.value));
                }
                s = line.wake.wait(s).unwrap();
            }
        };
        g.wait(job.value);
        let done = Instant::now();
        if let Some(before) = last.replace(done) {
            recent.push_back(done - before);
            if recent.len() > 9 {
                recent.pop_front();
            }
        }
        // Roblox is a whole frame ahead of the window: no time for a made-up picture.
        let late = next.is_some_and(|v| g.completed() >= v);
        let mut ok = true;
        if job.made && !late {
            ok = window.copy(g, line, made[job.index], job.value).is_some_and(|i| window.present(g, i));
        }
        let shown = if ok { window.copy(g, line, drawn[job.index], job.value) } else { None };
        window.wait(g, window.copies);
        line.free(job.index);
        if job.made && !late {
            std::thread::sleep((done + half_frame(&recent)).saturating_duration_since(Instant::now()));
        }
        if !shown.is_some_and(|i| window.present(g, i)) {
            let mut s = line.state.lock().unwrap();
            s.stale = true;
            line.wake.notify_all();
        }
    }
}

/// Frees the textures Roblox drew into: marked as the window's for the passes, but ours.
pub fn free_drawn(list: &[Id]) {
    for &t in list {
        if let Some(t) = texture(t) {
            let t: &mut Texture = t;
            t.borrowed = false;
        }
        release(t);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_hitch_does_not_move_the_middle() {
        let ms = Duration::from_millis;
        let recent: VecDeque<_> = [10, 10, 11, 90, 10].map(ms).into();
        assert_eq!(half_frame(&recent), ms(5));
        assert_eq!(half_frame(&VecDeque::new()), Duration::ZERO);
        assert_eq!(half_frame(&[ms(400)].into()), ms(25)); // a pause: the frame must not wait for long
    }
}
