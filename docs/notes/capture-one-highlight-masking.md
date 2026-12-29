# Capture One: highlight recovery and masking

Understanding only, from public sources, 2026-12-29. No app was opened or analyzed.
**[S]** = Capture One support page, read through search-engine summaries because the site refuses
direct fetches (403); check the page before relying on exact wording. **[W]** = page fetched directly.

## Highlight recovery

- **For the user:** the Highlight slider brings back detail in very bright areas by compressing tone and colour near the right of the histogram. [S: [Recovering details][rec]]
- **One clipped channel** may be repaired from the channels that still hold data; the method is not explained. [S: [HDR overview][hdr]]
- **Limits:** blown light sources and reflections are considered acceptable. [S: [Recovering details][rec]] A JPEG example had no recoverable sky colour or detail. [W: [Pro 7 blog][p7]]
- **Quality goals named for the Pro 7 engine:** more recovery range, accurate colour in recovered areas, smooth transitions into clipped data. [W: [Pro 7 blog][p7]]
- **Controls:** since version 20 the sliders start in the middle, so they add contrast as well as recover; White and Black sliders were added. [W: [Version 20 blog][v20]] Some support pages still say to drag right to recover, which looks outdated (our inference). [S: [Exposure][exp]]
- **Local use:** the tool works on layers, so a layer can add extra recovery. [W: [Pro 8 blog][p8]]

## Masking

- **For the user:** a mask limits a layer's adjustments to part of the photo. Limit: 16 layers per image. [S: [Layers and Masks][lay]]
- **AI masks** (Subject, Background, People, AI Select and others) work offline. Unedited Subject, Background and People masks are recomputed for each photo when copied. [S: [AI Masking][ai]]
- **Luma Range** selects by brightness. Falloff softens the tonal ends; Radius and Sensitivity control edge refinement. [S: [Editing Luma Range][luma]] Lower adjustment layers and all repair layers feed the mask, which refreshes when its dialog is reopened (13.1.1 behaviour). [S: [Luma calculations][calc]]
- **Combine Masks** (16.7) adds, subtracts or intersects masks in one layer slot. [S: [Combine Masks][comb]] Each part stays editable. [W: [Combining blog][cblog]] AI Select and brush parts arrive empty through a Style. [S: [Combine Masks][comb]]
- **Edges:** Refine Mask detects edges (hair, fur). [S: [Refine][ref]] Feather only softens, and suits noisy or low-contrast edges. [S: [Feather][fea]] Both require rasterizing a gradient, which loses its controls. [S: [Refine][ref], [Feather][fea]]

## Not documented in what we found

The recovery algorithm, what happens when all channels clip, the AI models, and whether a Luma Range mask follows later exposure edits automatically.

## Open questions for Latent

1. Latent clips at decode by default, so its Highlights slider cannot restore clipped channels. Should reconstruction become a visible option? [Latent: [ADR 0001][adr], [BACKLOG P4-1][bl]]
2. Which published method suits our cameras? darktable documents averaging nearby unclipped pixels (fast, can fail beside a different colour) and guided laplacians (slow, Bayer only, aimed at specular highlights). [W: [darktable manual][dt]]
3. How do we test it: colour error, or smoothness at the clipped edge? [Prompted by [Pro 7 blog][p7]]
4. Should a luminosity mask read the image before or after lower layers, and when should it refresh? [Prompted by [Luma calculations][calc]]
5. Should we store masks as editable recipes, as pixels, or both, and which should recompute when copied? [Prompted by [Combine Masks][comb], [AI Masking][ai]]

[rec]: https://support.captureone.com/hc/en-us/articles/360002602737-Recovering-details-in-the-highlights-and-shadows
[hdr]: https://support.captureone.com/hc/en-us/articles/360002610558-The-High-Dynamic-Range-tool-overview
[exp]: https://support.captureone.com/hc/en-us/articles/360002785697-Exposure
[p7]: https://www.captureone.com/blog/highlight-recovery-with-capture-one-pro-7
[p8]: https://www.captureone.com/blog/improved-hdr-tool
[v20]: https://www.captureone.com/blog/whats-new-in-capture-one-20
[lay]: https://support.captureone.com/hc/en-us/articles/360002601658-Overview-of-Layers-and-Masks
[ai]: https://support.captureone.com/hc/en-us/articles/14055231933853-AI-Masking
[luma]: https://support.captureone.com/hc/en-us/articles/360002622897-Editing-the-Luma-Range-Mask
[calc]: https://support.captureone.com/hc/en-us/articles/360009898637-Luma-Range-calculations
[comb]: https://support.captureone.com/hc/en-us/articles/31021514753053-Combine-Masks
[cblog]: https://www.captureone.com/blog/combining-masks-in-capture-one
[ref]: https://support.captureone.com/hc/en-us/articles/360002623297-Refining-the-mask-edge
[fea]: https://support.captureone.com/hc/en-us/articles/360002632858-Add-a-feather-to-the-mask-edge
[dt]: https://docs.darktable.org/usermanual/development/en/module-reference/processing-modules/highlight-reconstruction/
[adr]: ../decisions/0001-working-space-and-display-transform.md
[bl]: ../BACKLOG.md
