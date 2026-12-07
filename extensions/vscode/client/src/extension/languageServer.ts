import { isAbsolute, join, posix, relative, sep } from 'node:path';
import {
    CancellationToken,
    Hover,
    OutputChannel,
    Position,
    TextDocument,
    Uri,
    window,
    workspace,
} from 'vscode';
import type { Hover as LspHover } from 'vscode-languageclient/node';
import {
    Executable,
    LanguageClient,
    LanguageClientOptions,
} from 'vscode-languageclient/node';
import { errorMessage } from './xeno';

const RELOAD_PLUGINS = 'xenomorph.reloadPlugins';
const CONTAINER_WORKSPACE = '/workspace';

function uriConverters(root: string): NonNullable<LanguageClientOptions['uriConverters']> {
    return {
        code2Protocol(uri) {
            if (uri.scheme === 'file') {
                const path = relative(root, uri.fsPath);
                if (!isAbsolute(path) && path !== '..' && !path.startsWith(`..${sep}`)) {
                    return Uri.from({
                        scheme: 'file',
                        path: posix.join(CONTAINER_WORKSPACE, ...path.split(sep)),
                    }).toString();
                }
            }
            return uri.toString();
        },
        protocol2Code(value) {
            const uri = Uri.parse(value);
            if (uri.scheme === 'file' && !uri.authority) {
                const path = posix.relative(CONTAINER_WORKSPACE, uri.path);
                if (path !== '..' && !path.startsWith('../')) {
                    return Uri.file(join(root, ...path.split('/')));
                }
            }
            return uri;
        },
    };
}

/** A hover at an unfold level, see `XenomorphHoverProvider`. */
export interface UnfoldedHover {
    hover: Hover;
    canIncreaseVerbosity: boolean;
}

/** Owns the `xenomorph_lsp` process and its lifecycle. */
export class LanguageServer {
    public readonly documentSelector: { scheme: string; language: string; pattern?: string }[];
    private readonly client: LanguageClient;
    private readonly host: string;
    private readonly configurationError: string | undefined;
    private restarting: Promise<void> | undefined;

    public constructor(private readonly output: OutputChannel, version: string) {
        const settings = workspace.getConfiguration('xenomorph.lsp');
        const folder = workspace.workspaceFolders?.[0];
        const root = folder?.uri.fsPath;
        const useDocker = settings.get<string>('host', 'local') === 'docker';
        const server: Executable = {
            command: settings.get<string>('executable', 'xenomorph_lsp'),
            options: { cwd: root },
        };
        this.documentSelector = [{ scheme: 'file', language: 'xenomorph' }];
        const options: LanguageClientOptions = {
            documentSelector: this.documentSelector,
            outputChannel: output,
            middleware: {
                // The client registers the commands the server advertises;
                // plugin reloads go through here to report the outcome.
                executeCommand: (command, args, next) =>
                    command === RELOAD_PLUGINS
                        ? this.reloadPlugins(args)
                        : next(command, args),
                // Hovers come from `XenomorphHoverProvider`, which supports
                // unfolding through `xenomorph/hover`.
                provideHover: () => undefined,
            },
        };
        if (useDocker) {
            const image = settings.get<string>('dockerImage', '').trim() ||
                `ghcr.io/wingsmc/xenomorph-lsp:${version.replace('+', '_')}`;
            this.host = `Docker image ${image}`;
            if (folder?.uri.scheme === 'file' && root) {
                // Docker parses --mount as CSV, including paths containing commas.
                const source = `"source=${root.replaceAll('"', '""')}"`;
                server.command = 'docker';
                server.args = [
                    'run', '--rm', '--interactive',
                    '--mount', `type=bind,${source},target=${CONTAINER_WORKSPACE},readonly`,
                    '--workdir', CONTAINER_WORKSPACE, '--', image,
                ];
                const pattern = root.replaceAll(sep, '/').replace(/[?*\[\]{}]/g, (char) => `[${char}]`);
                this.documentSelector[0] = {
                    scheme: 'file',
                    language: 'xenomorph',
                    pattern: `${pattern.endsWith('/') ? pattern : pattern + '/'}**/*`,
                };
                options.workspaceFolder = folder;
                options.uriConverters = uriConverters(root);
            } else {
                this.configurationError = 'Open a local workspace folder to start the Docker LSP.';
            }
        } else {
            this.host = server.command;
        }
        this.client = new LanguageClient(
            'xenomorph_language_client',
            'Xenomorph Language Client',
            { run: server, debug: server },
            options,
        );
    }

    public async start(): Promise<void> {
        this.output.appendLine(`[LSP] Starting ${this.host}.`);
        try {
            this.checkConfiguration();
            await this.client.start();
        } catch (error) {
            const message = errorMessage(error);
            this.output.appendLine(`[LSP] Failed to start: ${message}`);
            void window.showErrorMessage(
                `Xenomorph LSP failed to start (${this.host}). ${message}`,
            );
        }
    }

    public restart(reason: string): Promise<void> {
        this.restarting ??= this.doRestart(reason).finally(() => {
            this.restarting = undefined;
        });
        return this.restarting;
    }

    public async stop(): Promise<void> {
        await this.restarting?.catch(() => undefined);
        try {
            await this.client.stop();
        } catch {
            await this.client.dispose().catch(() => undefined);
        }
    }

    /** Requests the hover at `position` with types unfolded `verbosity` levels. */
    public async hover(
        document: TextDocument,
        position: Position,
        verbosity: number,
        token: CancellationToken,
    ): Promise<UnfoldedHover | undefined> {
        if (!this.client.isRunning()) {
            return undefined;
        }
        const result = await this.client.sendRequest<
            (LspHover & { canIncreaseVerbosity: boolean }) | null
        >(
            'xenomorph/hover',
            {
                textDocument: { uri: this.client.code2ProtocolConverter.asUri(document.uri) },
                position: { line: position.line, character: position.character },
                verbosity,
            },
            token,
        );
        const hover = this.client.protocol2CodeConverter.asHover(result);
        return result && hover
            ? { hover, canIncreaseVerbosity: result.canIncreaseVerbosity }
            : undefined;
    }

    private async doRestart(reason: string): Promise<void> {
        this.output.appendLine(`[LSP] Restarting (${reason})...`);
        try {
            this.checkConfiguration();
            await this.client.restart();
            this.output.appendLine('[LSP] Restarted successfully.');
        } catch (error) {
            const message = errorMessage(error);
            this.output.appendLine(`[LSP] Restart failed: ${message}`);
            this.output.show(true);
            void window.showErrorMessage(
                `Xenomorph LSP failed to restart. ${message}`,
            );
        }
    }

    private checkConfiguration(): void {
        if (this.configurationError) {
            throw new Error(this.configurationError);
        }
    }

    private async reloadPlugins(args: unknown[]): Promise<void> {
        if (!this.client.isRunning()) {
            void window.showErrorMessage('The Xenomorph LSP is not running.');
            return;
        }
        try {
            await this.client.sendRequest('workspace/executeCommand', {
                command: RELOAD_PLUGINS,
                arguments: args,
            });
            this.output.appendLine(
                '[LSP] Plugins reloaded without restarting the server.',
            );
        } catch (error) {
            const message = errorMessage(error);
            this.output.appendLine(`[LSP] Plugin reload failed: ${message}`);
            void window.showErrorMessage(
                `Xenomorph plugin reload failed. ${message}`,
            );
        }
    }
}
