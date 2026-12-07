import { spawnSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

const root = new URL('../', import.meta.url);
const { version } = JSON.parse(readFileSync(new URL('package.json', root), 'utf8'));
const tag = version.replace('+', '_');
const env = {
    ...process.env,
    VERSION: version,
    CLI_IMAGE: process.env.CLI_IMAGE || `xeno:${tag}`,
    LSP_IMAGE: process.env.LSP_IMAGE || `xenomorph-lsp:${tag}`,
};
for (const name of ['HTTP_PROXY', 'HTTPS_PROXY', 'NO_PROXY']) {
    const proxy = process.env[name] || process.env[name.toLowerCase()];
    if (proxy) env[name] = proxy;
}

const result = spawnSync(
    'docker',
    ['buildx', 'bake', '-f', 'docker/docker-bake.hcl', ...process.argv.slice(2)],
    { cwd: fileURLToPath(root), env, stdio: 'inherit' },
);
if (result.error) {
    console.error(`Could not run Docker Buildx: ${result.error.message}`);
}
process.exitCode = result.status ?? 1;
