const fonts = new Map<string, string>();
let context: CanvasRenderingContext2D | null | undefined;

/**
 * Rendered width of `text` in pixels. `font` is a CSS font shorthand whose
 * `var(--name)` references resolve against `<body>`.
 */
export function textWidth(text: string, font: string): number {
    context ??= document.createElement('canvas').getContext('2d');
    if (!context) {
        return text.length * 8;
    }
    let resolved = fonts.get(font);
    if (resolved === undefined) {
        const style = getComputedStyle(document.body);
        resolved = font.replace(
            /var\((--[\w-]+)\)/g,
            (_, name: string) => style.getPropertyValue(name).trim() || 'sans-serif',
        );
        fonts.set(font, resolved);
    }
    context.font = resolved;
    return context.measureText(text).width;
}
