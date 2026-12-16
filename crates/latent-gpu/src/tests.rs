//! Tests for GPU rendering pipeline.

#[cfg(test)]
mod tests {
    use crate::{GpuContext, GpuRenderer};
    use latent_edit::{EditKernel, EditParams};
    use std::sync::Arc;

    #[tokio::test]
    async fn gpu_context_creation() {
        let ctx = GpuContext::new().await.expect("GPU adapter required");
        println!("GPU adapter: {:?}", ctx.adapter_info());
    }

    #[tokio::test]
    async fn gpu_edit_kernel_matches_cpu() {
        let ctx = Arc::new(GpuContext::new().await.expect("GPU adapter required"));
        let renderer = GpuRenderer::new(ctx).expect("Failed to create GPU renderer");

        let params = EditParams {
            exposure: 0.5,
            temperature: 25.0,
            tint: -10.0,
            contrast: 40.0,
            saturation: -30.0,
            ..Default::default()
        };
        let reference_white = 1.0;
        let kernel = EditKernel::new(&params, reference_white);
        let uniforms = kernel.gpu_uniforms();

        // Mix of neutrals, near-black, and saturated colours (scene-linear AP1).
        let input = [
            0.18, 0.18, 0.18, // mid grey (contrast pivot)
            0.04, 0.002, 0.0, // near black / tinted
            0.5, 0.1, 0.05, // warm
            0.05, 0.3, 0.4, // cool
            1.0, 0.0, 0.0, // pure R
            0.0, 1.0, 0.0, // pure G
            0.0, 0.0, 1.0, // pure B
            0.0, 0.0, 0.0, // black
        ];

        let mut cpu = input.to_vec();
        kernel.process_scene_row(&mut cpu);

        let gpu = renderer
            .process_edit_kernel_uniforms(&input, &uniforms)
            .expect("GPU EditKernel failed");
        assert_eq!(gpu.len(), cpu.len());

        // Metal f32 pow can differ slightly from CPU; keep 1e-4 as the contract.
        for (i, (actual, expected)) in gpu.iter().zip(cpu.iter()).enumerate() {
            let err = (actual - expected).abs();
            assert!(
                err < 1e-4,
                "sample {i}: GPU {actual} vs CPU {expected} (abs err {err})"
            );
        }

        // Convenience path should match the uniforms path.
        let via_params = renderer
            .process_edit_params(&input, &params, reference_white)
            .expect("process_edit_params failed");
        for (a, b) in via_params.iter().zip(gpu.iter()) {
            assert!((a - b).abs() < 1e-6);
        }

        assert!(renderer
            .process_edit_kernel_uniforms(&[], &uniforms)
            .unwrap()
            .is_empty());
        assert!(renderer
            .process_edit_kernel(&input[..4], [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]], 1., 1., 1., [0.27, 0.67, 0.06])
            .is_err());
    }

    #[tokio::test]
    async fn gpu_aces_transform() {
        let ctx = Arc::new(GpuContext::new().await.expect("GPU adapter required"));
        let renderer = GpuRenderer::new(ctx).expect("Failed to create GPU renderer");

        let input = [
            0.18, 0.18, 0.18, 0.04, 0.002, 0.0, 1., 0., 0., 0., 1., 0., 0., 0., 1.,
        ];
        let output = renderer.process_aces(&input, 2.0, 1.0).unwrap();
        assert_eq!(output.len(), input.len());
        let tone = latent_color::DisplayTransform {
            exposure_stops: 1.0,
            ..Default::default()
        };
        let mut expected = [0.0; 15];
        tone.apply_slice(&input, &mut expected);
        for (actual, target) in output.iter().zip(expected) {
            assert!((actual - target).abs() < 1e-4, "{actual} vs {target}");
        }
        assert!(renderer.process_aces(&[], 1., 1.).unwrap().is_empty());
        assert!(renderer.process_aces(&input[..4], 1., 1.).is_err());
    }

    #[tokio::test]
    async fn gpu_srgb_encoding() {
        let ctx = Arc::new(GpuContext::new().await.expect("GPU adapter required"));
        let renderer = GpuRenderer::new(ctx).expect("Failed to create GPU renderer");

        // Test with display-linear grey (0.18)
        let input = vec![0.18f32; 12]; // 4 pixels * 3 channels

        let output = renderer.encode_srgb(&input).expect("GPU encoding failed");

        assert_eq!(output.len(), 12); // 4 pixels * 3 bytes

        // sRGB encoding of 0.18 should be around 118 (0.461 * 255)
        let expected = output[0];
        for &v in &output {
            assert_eq!(v, expected, "Non-uniform output");
        }

        // Should be in valid sRGB range
        assert!(
            expected > 100 && expected < 130,
            "Unexpected sRGB value: {}",
            expected
        );

        println!("GPU sRGB output for 0.18 linear: {}", expected);
    }
}
