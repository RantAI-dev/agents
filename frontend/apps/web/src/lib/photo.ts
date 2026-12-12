/** Photos never show above 48 px, so this stays sharp on 3x screens and always fits the upload cap. */
const PHOTO_SIDE = 256;
const MAX_SOURCE_BYTES = 20 * 1024 * 1024;

/** Message is safe to show as is. */
export class PhotoError extends Error {}

export interface CropBox {
  x: number;
  y: number;
  side: number;
}

/** The largest centred square. */
export function centreSquare(width: number, height: number): CropBox {
  const side = Math.min(width, height);
  return { x: (width - side) / 2, y: (height - side) / 2, side };
}

/** Base64 without the `data:` prefix, which is what the API takes. */
export function base64Of(dataUrl: string): string {
  return dataUrl.slice(dataUrl.indexOf(",") + 1);
}

/**
 * A picked file as a small square `data:` URL. Redrawing it also drops the location and camera data
 * a phone writes into its photos.
 */
export async function squarePhoto(file: Blob): Promise<string> {
  if (file.size > MAX_SOURCE_BYTES) throw new PhotoError("Pick an image under 20 MB.");
  let bitmap: ImageBitmap;
  try {
    bitmap = await createImageBitmap(file);
  } catch {
    throw new PhotoError("That file can't be read as an image. Try a JPG or PNG.");
  }
  try {
    const canvas = document.createElement("canvas");
    canvas.width = PHOTO_SIDE;
    canvas.height = PHOTO_SIDE;
    const ctx = canvas.getContext("2d");
    if (!ctx) throw new PhotoError("This browser can't resize images.");
    const { x, y, side } = centreSquare(bitmap.width, bitmap.height);
    ctx.imageSmoothingQuality = "high";
    ctx.drawImage(bitmap, x, y, side, side, 0, 0, PHOTO_SIDE, PHOTO_SIDE);
    // Safari has no WebP encoder and answers with PNG, which the API also takes.
    return canvas.toDataURL("image/webp", 0.9);
  } finally {
    bitmap.close();
  }
}
