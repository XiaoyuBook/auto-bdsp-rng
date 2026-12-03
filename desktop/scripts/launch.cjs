const path = require('node:path');
const { parseArgs } = require('node:util');
const { desktop, frontend, requireWindowsX64, requirePath, run, buildFrontend, electronDistribution, report } = require('./common.cjs');

report(() => {
  const { values } = parseArgs({ options: {
    build: { type: 'boolean' },
    dev: { type: 'boolean' },
    'electron-dir': { type: 'string' },
  } });
  requireWindowsX64();
  const { executable } = electronDistribution(values['electron-dir']);
  if (values.build) buildFrontend();
  if (!values.dev) {
    requirePath(path.join(frontend, 'dist', 'index.html'), 'file', 'Run npm run build in desktop or pass --build.');
  }
  requirePath(path.join(desktop, 'main.cjs'), 'file');
  run(executable, [desktop, ...(values.dev ? ['--dev'] : [])], { cwd: desktop, windowsHide: false });
});
