import {
    commands,
    ExtensionContext,
    languages,
    OutputChannel,
    Position,
    QuickPickItem,
    Range,
    Selection,
    TextEditorRevealType,
    Uri,
    ViewColumn,
    window,
    workspace,
} from 'vscode';
import type {
    AstViewData,
    ModuleGraph,
    TypeGraph,
    TypeGraphViewData,
    WebviewMessage,
} from '../shared/protocol';
import { XenomorphCodeLensProvider } from './codeLens';
import { XenomorphHoverProvider } from './hover';
import { LanguageServer } from './languageServer';
import { logAst, logDebug, logModuleGraph, logParse } from './log';
import {
    offsetResult,
    resolveTarget,
    resolveWorkspaceFolder,
    SourceTarget,
    toRange,
} from './targets';
import { ViewPanel } from './viewPanel';
import { errorMessage, inspect, isInspectRange, moduleGraph, typeGraph } from './xeno';

type InspectMode = 'parse' | 'debug' | 'ast';

let server: LanguageServer | undefined;

export function activate(context: ExtensionContext): void {
    const output = window.createOutputChannel('Xenomorph');
    const codeLens = new XenomorphCodeLensProvider(output);
    const astPanel = new ViewPanel<AstViewData>(context.extensionUri, 'ast', revealRange);
    const graphPanel = new ViewPanel<ModuleGraph>(context.extensionUri, 'graph', openModule);
    const typesPanel = new ViewPanel<TypeGraphViewData>(context.extensionUri, 'types', openModule);
    server = new LanguageServer(output, context.extension.packageJSON.version);

    const inspectCommand = (mode: InspectMode) => (target?: SourceTarget) =>
        reportErrors(output, 'Inspector', () =>
            runInspection(output, astPanel, mode, target),
        );
    const graphCommand = (asJson: boolean) => () =>
        reportErrors(output, 'Module Graph', () =>
            showModuleGraph(output, graphPanel, asJson),
        );
    const lsp = server;

    context.subscriptions.push(
        output,
        codeLens,
        astPanel,
        graphPanel,
        typesPanel,
        languages.registerCodeLensProvider(
            { language: 'xenomorph', scheme: 'file' },
            codeLens,
        ),
        languages.registerHoverProvider(
            lsp.documentSelector,
            new XenomorphHoverProvider(server),
        ),
        commands.registerCommand('xenomorph.parse', inspectCommand('parse')),
        commands.registerCommand('xenomorph.debug', inspectCommand('debug')),
        commands.registerCommand('xenomorph.showAst', inspectCommand('ast')),
        commands.registerCommand('xenomorph.showModuleGraph', graphCommand(false)),
        commands.registerCommand('xenomorph.showModuleGraphJson', graphCommand(true)),
        commands.registerCommand('xenomorph.showTypeGraph', () =>
            reportErrors(output, 'Type Graph', () => showTypeGraph(typesPanel)),
        ),
        commands.registerCommand('xenomorph.showTypeInGraph', () =>
            reportErrors(output, 'Type Graph', () => showTypeAtCursor(typesPanel)),
        ),
        commands.registerCommand('xenomorph.restartLsp', () =>
            lsp.restart('manual command'),
        ),
    );

    void server.start();
}

export async function deactivate(): Promise<void> {
    await server?.stop();
    server = undefined;
}

async function runInspection(
    output: OutputChannel,
    astPanel: ViewPanel<AstViewData>,
    mode: InspectMode,
    sourceTarget?: SourceTarget,
): Promise<void> {
    const target = await resolveTarget(sourceTarget);
    if (!target) {
        return;
    }
    const result = await inspect(target.source, target.document.uri);
    if (target.range) {
        offsetResult(result, target.range.start);
    }

    switch (mode) {
        case 'parse':
            logParse(output, target.label, result);
            output.show(true);
            break;
        case 'debug':
            logDebug(output, target.label, result);
            output.show(true);
            break;
        case 'ast': {
            logAst(output, target.label, result);
            const where = target.range
                ? `line ${target.range.start.line + 1}`
                : target.document.uri.path.split('/').pop();
            astPanel.show(`Xenomorph AST · ${where}`, {
                uri: target.document.uri.toString(),
                label: target.label,
                ast: result.ast,
                diagnostics: result.diagnostics,
            });
            break;
        }
    }
}

async function showModuleGraph(
    output: OutputChannel,
    graphPanel: ViewPanel<ModuleGraph>,
    asJson: boolean,
): Promise<void> {
    const folder = await resolveWorkspaceFolder();
    if (!folder) {
        return;
    }
    const graph = await moduleGraph(folder);
    logModuleGraph(output, graph);

    if (!asJson) {
        graphPanel.show(`Xenomorph Module Graph · ${graph.entry}`, graph);
        return;
    }
    const document = await workspace.openTextDocument({
        content: JSON.stringify(graph, null, 2),
        language: 'json',
    });
    await window.showTextDocument(document, ViewColumn.Beside);
}

async function showTypeGraph(
    typesPanel: ViewPanel<TypeGraphViewData>,
): Promise<void> {
    const folder = await resolveWorkspaceFolder();
    if (!folder) {
        return;
    }
    const graph = await typeGraph(folder);
    const items: QuickPickItem[] = [...graph.types]
        .sort((a, b) => Number(!a.module) - Number(!b.module) || a.name.localeCompare(b.name))
        .map((type) => ({
            label: type.name,
            description: type.module ?? 'built-in / plugin',
        }));
    const picked = await window.showQuickPick(items, {
        canPickMany: true,
        matchOnDescription: true,
        placeHolder: 'Select the types to inspect',
    });
    if (!picked?.length) {
        return;
    }
    const roots = picked.map((item) => item.label);
    showTypes(typesPanel, graph, roots);
}

/** Opens the type graph for the type name under the cursor. */
async function showTypeAtCursor(
    typesPanel: ViewPanel<TypeGraphViewData>,
): Promise<void> {
    const editor = window.activeTextEditor;
    if (editor?.document.languageId !== 'xenomorph') {
        void window.showInformationMessage('Open a Xenomorph document first.');
        return;
    }
    const range = editor.document.getWordRangeAtPosition(
        editor.selection.active,
        /[A-Za-z_]\w*(?:::[A-Za-z_]\w*)*/,
    );
    const word = range && editor.document.getText(range);
    if (!word) {
        void window.showInformationMessage('Place the cursor on a type name.');
        return;
    }
    const folder = await resolveWorkspaceFolder();
    if (!folder) {
        return;
    }
    const graph = await typeGraph(folder);
    // Fall back to the unqualified name, e.g. `TS::symbol` -> `symbol`.
    const name = [word, word.split('::').pop()].find((candidate) =>
        graph.types.some((type) => type.name === candidate),
    );
    if (!name) {
        void window.showInformationMessage(`'${word}' is not a known type.`);
        return;
    }
    showTypes(typesPanel, graph, [name]);
}

function showTypes(
    typesPanel: ViewPanel<TypeGraphViewData>,
    graph: TypeGraph,
    roots: string[],
): void {
    typesPanel.show(`Xenomorph Type Graph · ${roots.join(', ')}`, { graph, roots });
}

async function revealRange(message: WebviewMessage): Promise<void> {
    if (message.type !== 'reveal' || !isInspectRange(message.range)) {
        return;
    }
    const document = await workspace.openTextDocument(Uri.parse(message.uri));
    const range = document.validateRange(toRange(message.range));
    const editor = await window.showTextDocument(document, {
        viewColumn: ViewColumn.One,
        preserveFocus: true,
    });
    editor.selection = new Selection(range.start, range.end);
    editor.revealRange(range, TextEditorRevealType.InCenterIfOutsideViewport);
}

async function openModule(message: WebviewMessage): Promise<void> {
    if (message.type !== 'open' || typeof message.path !== 'string') {
        return;
    }
    const document = await workspace.openTextDocument(Uri.file(message.path));
    const editor = await window.showTextDocument(document, {
        viewColumn: ViewColumn.One,
        preserveFocus: true,
    });
    if (message.position) {
        const { line, character } = message.position;
        const position = document.validatePosition(new Position(line, character));
        editor.selection = new Selection(position, position);
        editor.revealRange(
            new Range(position, position),
            TextEditorRevealType.InCenterIfOutsideViewport,
        );
    }
}

async function reportErrors(
    output: OutputChannel,
    source: string,
    action: () => Promise<void>,
): Promise<void> {
    try {
        await action();
    } catch (error) {
        const message = errorMessage(error);
        output.appendLine(`[${source}] ${message}`);
        output.show(true);
        void window.showErrorMessage(message);
    }
}
