// Optional artwork rebuild. See embedded/boards/stm32/f103-core/README.md for the pinned renderer.
// The firmware build uses the checked-in RGB565 runs and needs neither Node nor fonts.
const fs = require("node:fs");
const path = require("node:path");
const { Resvg } = require("@resvg/resvg-js");

const svg = fs.readFileSync(path.join(__dirname, "gienah.svg"));
const { width, height, pixels } = new Resvg(svg, { font: { loadSystemFonts: false } }).render();
if (width !== 480 || height !== 256) throw new Error("Expected 480 x 256 artwork");

const output = [];
for (let i = 0; i < pixels.length; i += 4) {
  if (pixels[i + 3] !== 255) throw new Error("Expected opaque artwork");
  const rgb = ((pixels[i] >> 3) << 11) | ((pixels[i + 1] >> 2) << 5) | (pixels[i + 2] >> 3);
  const last = output.length - 3;
  if (last >= 0 && output[last] < 255 && (output[last + 1] | (output[last + 2] << 8)) === rgb) {
    output[last]++;
  } else {
    output.push(1, rgb & 255, rgb >> 8);
  }
}
fs.writeFileSync(path.join(__dirname, "gienah.rle"), Buffer.from(output));
