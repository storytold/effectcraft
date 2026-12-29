//! #4982: the render-queue worker needs more than Rust's 2 MiB default stack for a template render,
//! so its thread is built with a larger one.

/// Use about 3 MiB of stack by recursion (768 frames of 4 KiB), which the 2 MiB default cannot hold.
fn burn(depth: u32) -> u64 {
    let mut frame = [0u8; 4096];
    frame[0] = depth as u8;
    std::hint::black_box(&mut frame);
    if depth == 0 { u64::from(frame[0]) } else { burn(depth - 1) + u64::from(frame[depth as usize % 4096]) }
}

#[test]
fn the_render_queue_thread_has_room_for_a_deep_render() {
    let worker = crate::render_queue::render_thread_builder().spawn(|| burn(768)).expect("spawn");
    assert!(worker.join().is_ok());
}
