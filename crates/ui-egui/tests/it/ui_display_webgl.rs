//! The viewer's display pass runs in the browser too (#3346), where eframe falls back to WebGL2
//! without WebGPU. wgpu translates the shader to GLSL ES 3.00 there when it makes the pipelines;
//! a construct that version lacks would leave the 32 bpc viewer blank, and no native adapter
//! translates it. The translation is checked here, with the options wgpu's WebGL backend uses.

use eframe::wgpu::naga;
use naga::back::glsl;

#[test]
fn display_pass_shader_translates_to_webgl2_glsl() {
    let src = include_str!("../../src/display_gpu.wgsl");
    let module = naga::front::wgsl::parse_str(src).expect("WGSL");
    let info = naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::empty()).validate(&module).expect("valid");
    let options = glsl::Options {
        version: glsl::Version::Embedded { version: 300, is_webgl: true },
        writer_flags: glsl::WriterFlags::ADJUST_COORDINATE_SPACE | glsl::WriterFlags::FORCE_POINT_SIZE,
        ..Default::default()
    };
    assert!(module.entry_points.len() >= 3, "the vertex stage, the pass and the mips");
    for ep in &module.entry_points {
        let pipeline = glsl::PipelineOptions { shader_stage: ep.stage, entry_point: ep.name.clone(), multiview: None };
        let mut out = String::new();
        glsl::Writer::new(&mut out, &module, &info, &options, &pipeline, naga::proc::BoundsCheckPolicies::default())
            .and_then(|mut w| w.write())
            .unwrap_or_else(|e| panic!("{}: {e}", ep.name));
        assert!(out.starts_with("#version 300 es"), "{}", ep.name);
    }
}
