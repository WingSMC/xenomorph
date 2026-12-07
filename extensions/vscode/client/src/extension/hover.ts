import {
    CancellationToken,
    Hover,
    HoverContext,
    HoverProvider,
    Position,
    TextDocument,
    VerboseHover,
    workspace,
} from 'vscode';
import type { LanguageServer } from './languageServer';

/**
 * Hovers with the editor's +/- verbosity buttons; each level unfolds the
 * referenced workspace types one step further.
 */
export class XenomorphHoverProvider implements HoverProvider {
    private last: [Hover, number] | undefined;

    public constructor(private readonly server: LanguageServer) {}

    public async provideHover(
        document: TextDocument,
        position: Position,
        token: CancellationToken,
        context?: HoverContext,
    ): Promise<Hover | undefined> {
        const level = Math.max(
            0,
            this.previousLevel(document, context?.previousHover) +
                (context?.verbosityDelta ?? 0),
        );
        const result = await this.server.hover(document, position, level, token);
        if (!result) {
            return undefined;
        }
        const { contents, range } = result.hover;
        const hover =
            typeof VerboseHover === 'function'
                ? new VerboseHover(contents, range, result.canIncreaseVerbosity, level > 0)
                : new Hover(contents, range);
        this.last = [hover, level];
        return hover;
    }

    // Without the proposed API there are no +/- buttons, so the setting is the only level.
    private previousLevel(document: TextDocument, previous: Hover | undefined): number {
        if (previous && this.last?.[0] === previous) {
            return this.last[1];
        }
        return workspace
            .getConfiguration('xenomorph.hover', document)
            .get<number>('verbosity', 0);
    }
}
