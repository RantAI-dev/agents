/* tslint:disable */
/* eslint-disable */

export class MotionFilm {
    private constructor();
    free(): void;
    [Symbol.dispose](): void;
    /**
     * Register the decoded normalized PNG for an asset id.
     *
     * # Errors
     * Throws `asset_unavailable` when the PNG is missing, invalid or the wrong size.
     */
    addStillPng(asset_id: string, png: Uint8Array | number[]): void;
    /**
     * JSON bounds or `undefined`.
     */
    bounds(frame: number, layer_id: string): string | undefined;
    /**
     * Lowercase hex SHA-256 of the canonical draw list.
     *
     * # Errors
     * Throws `frame_out_of_range`.
     */
    drawListHash(frame: number): string;
    /**
     * Canonical binary draw list for a frame.
     *
     * # Errors
     * Throws `frame_out_of_range`.
     */
    drawList(frame: number): Uint8Array;
    /**
     * JSON array of hits, topmost first.
     */
    hitTest(frame: number, x: number, y: number): string;
    /**
     * Validate a scene, prepare its text layout and return a film.
     *
     * # Errors
     * Throws a JSON `MotionError` or `EngineError`.
     */
    static load(scene_json: string, max_schema: number, fonts: MotionFonts): MotionFilm;
    /**
     * JSON `Pose` or `undefined`.
     */
    pose(frame: number, layer_id: string): string | undefined;
    /**
     * JSON `[x, y]` projection or `undefined`.
     */
    project(frame: number, layer_id: string, u: number, v: number): string | undefined;
    /**
     * Rasterise a frame.
     *
     * # Errors
     * Throws a JSON `EngineError`.
     */
    render(frame: number, width: number, height: number): Uint8Array;
    /**
     * The id of the shot that owns `frame`, or `undefined` past the end.
     */
    shotAt(frame: number): string | undefined;
    /**
     * JSON `TransitionInfo` when `frame` is inside a shot transition, else `undefined`.
     */
    transitionAt(frame: number): string | undefined;
    /**
     * Total duration in frames.
     */
    readonly durationFrames: number;
}

/**
 * Packaged face bytes verified against `fonts.json`.
 */
export class MotionFonts {
    private constructor();
    free(): void;
    [Symbol.dispose](): void;
    /**
     * Build a verified font set from `names` and `files`.
     *
     * # Errors
     * Throws `{"code":"font_unavailable","path":""}` on a hash mismatch.
     */
    static fromFiles(names: string[], files: any[]): MotionFonts;
}

/**
 * One `detmath` function by name, so E02 can compare the WebAssembly build with the reference table.
 *
 * # Errors
 * Throws `{"code":"unknown_function","path":""}` for a name outside the table's five.
 */
export function detmath(kind: string, x: number): number;

/**
 * `ENGINE_FINGERPRINT`.
 */
export function engineFingerprint(): string;

/**
 * One easing segment at normalized time `t` (§11.10), for the E01 `ease` cases.
 *
 * # Errors
 * Throws `{"code":"invalid_ease","path":""}` when `ease_json` is not an ease.
 */
export function evalEase(ease_json: string, t: number, segment_frames: number): number;

/**
 * SHA-256 of the packaged `fonts.json`; with the fingerprint it tells a stale web build apart.
 */
export function fontManifestHash(): string;

export type InitInput = RequestInfo | URL | Response | BufferSource | WebAssembly.Module;

export interface InitOutput {
    readonly memory: WebAssembly.Memory;
    readonly __wbg_motionfilm_free: (a: number, b: number) => void;
    readonly __wbg_motionfonts_free: (a: number, b: number) => void;
    readonly detmath: (a: number, b: number, c: number, d: number) => void;
    readonly engineFingerprint: (a: number) => void;
    readonly evalEase: (a: number, b: number, c: number, d: number, e: number) => void;
    readonly fontManifestHash: (a: number) => void;
    readonly motionfilm_addStillPng: (a: number, b: number, c: number, d: number, e: number, f: number) => void;
    readonly motionfilm_bounds: (a: number, b: number, c: number, d: number, e: number) => void;
    readonly motionfilm_drawList: (a: number, b: number, c: number) => void;
    readonly motionfilm_drawListHash: (a: number, b: number, c: number) => void;
    readonly motionfilm_duration_frames: (a: number) => number;
    readonly motionfilm_hitTest: (a: number, b: number, c: number, d: number, e: number) => void;
    readonly motionfilm_load: (a: number, b: number, c: number, d: number, e: number) => void;
    readonly motionfilm_pose: (a: number, b: number, c: number, d: number, e: number) => void;
    readonly motionfilm_project: (a: number, b: number, c: number, d: number, e: number, f: number, g: number) => void;
    readonly motionfilm_render: (a: number, b: number, c: number, d: number, e: number) => void;
    readonly motionfilm_shotAt: (a: number, b: number, c: number) => void;
    readonly motionfilm_transitionAt: (a: number, b: number, c: number) => void;
    readonly motionfonts_fromFiles: (a: number, b: number, c: number, d: number, e: number) => void;
    readonly __wbindgen_export: (a: number, b: number) => number;
    readonly __wbindgen_export2: (a: number, b: number, c: number) => void;
    readonly __wbindgen_export3: (a: number) => void;
    readonly __wbindgen_export4: () => number;
    readonly __wbindgen_externrefs: WebAssembly.Table;
    readonly __wbindgen_export5: (a: number, b: number, c: number, d: number) => number;
    readonly __wbindgen_add_to_stack_pointer: (a: number) => number;
    readonly __wbindgen_export6: (a: number) => void;
    readonly __wbindgen_export7: (a: number, b: number) => void;
    readonly __wbindgen_start: () => void;
}

export type SyncInitInput = BufferSource | WebAssembly.Module;

/**
 * Instantiates the given `module`, which can either be bytes or
 * a precompiled `WebAssembly.Module`.
 *
 * @param {{ module: SyncInitInput }} module - Passing `SyncInitInput` directly is deprecated.
 *
 * @returns {InitOutput}
 */
export function initSync(module: { module: SyncInitInput } | SyncInitInput): InitOutput;

/**
 * If `module_or_path` is {RequestInfo} or {URL}, makes a request and
 * for everything else, calls `WebAssembly.instantiate` directly.
 *
 * @param {{ module_or_path: InitInput | Promise<InitInput> }} module_or_path - Passing `InitInput` directly is deprecated.
 *
 * @returns {Promise<InitOutput>}
 */
export default function __wbg_init (module_or_path?: { module_or_path: InitInput | Promise<InitInput> } | InitInput | Promise<InitInput>): Promise<InitOutput>;
