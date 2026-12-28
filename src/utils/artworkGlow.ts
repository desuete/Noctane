type Glow = { core: string; edge: string };

// Vote by chroma so black borders, white lettering and specular highlights
// don't outweigh the colors in the artwork.
export function artworkPalette(pixels: Uint8ClampedArray): Glow | null {
  const weights = new Uint32Array(24);
  for (let i = 0; i < pixels.length; i += 4) {
    if (pixels[i + 3] < 128) continue;
    const r = pixels[i], g = pixels[i + 1], b = pixels[i + 2];
    const max = Math.max(r, g, b);
    const chroma = max - Math.min(r, g, b);
    if (chroma < 18 || max < 36) continue;
    const hue = max === r ? (g - b) / chroma
      : max === g ? 2 + (b - r) / chroma : 4 + (r - g) / chroma;
    weights[Math.round((hue + 6) * 4) % 24] += chroma;
  }

  const peak = Math.max(...weights);
  // Ignore isolated colored specks on otherwise monochrome covers.
  if (peak <= pixels.length) return null;
  const primary = weights.indexOf(peak);
  // Prefer a contrasting swatch from the cover, or the opposite hue for a single-color cover.
  let secondary = (primary + 12) % 24;
  let best = 0;
  for (let i = 0; i < weights.length; i++) {
    const delta = Math.abs(i - primary);
    const distance = Math.min(delta, 24 - delta);
    const score = weights[i] * distance;
    if (distance >= 4 && score > best) {
      secondary = i;
      best = score;
    }
  }

  // Greens and yellows look brighter at the same HSL lightness.
  const green = Math.max(0, Math.min(1, (8 - Math.abs(primary - 8)) / 4));
  const lightness = 22 - green * 6;
  const edge = (bin: number) => `hsl(${bin * 15} 42% ${lightness * .45}%)`;
  return {
    core: `hsl(${primary * 15} 52% ${lightness}%)`,
    edge: `color-mix(in srgb, ${edge(primary)} 82%, ${edge(secondary)})`,
  };
}

async function sampleArtwork(src: string) {
  if (!/^(?:https?:\/\/|asset:\/\/localhost\/)/i.test(src)) return null;
  // Keep CORS requirements off the visible cover. A blocked sample can safely fail.
  const image = new Image();
  image.crossOrigin = "anonymous";
  image.fetchPriority = "low";
  image.src = src;
  await image.decode();
  const canvas = document.createElement("canvas");
  const size = 24;
  canvas.width = canvas.height = size;
  const ctx = canvas.getContext("2d");
  if (!ctx) return null;
  ctx.drawImage(image, 0, 0, size, size);
  return artworkPalette(ctx.getImageData(0, 0, size, size).data);
}

const palettes = new Map<string, Promise<Glow | null>>();

export function artworkGlow(src: string) {
  const cached = palettes.get(src);
  if (cached) return cached;
  const result = sampleArtwork(src).catch(() => null);
  if (palettes.size >= 64) palettes.delete(palettes.keys().next().value!);
  palettes.set(src, result);
  return result;
}
