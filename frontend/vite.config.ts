import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { releaseFiles } from './scripts/assets.mjs';

export default defineConfig({
  plugins: [react(), {
    name: 'bdsp-release-assets',
    apply: 'build',
    generateBundle(_, bundle) {
      // 打包后标识符可能已被压缩，同时从依赖图拒绝开发样例进入任一分块。
      for (const item of Object.values(bundle)) {
        if (item.type === 'chunk' && Object.keys(item.modules).some((id) => /[/\\]src[/\\]sample[/\\]/.test(id))) {
          this.error(`正式分块 ${item.fileName} 引用了开发样例`);
        }
      }
      for (const [fileName] of releaseFiles(__dirname)) {
        this.emitFile({ type: 'asset', fileName, source: readFileSync(resolve(__dirname, 'public', fileName)) });
      }
    },
  }],
  // 开发继续提供 public，发布时避免将整个目录原样复制。
  build: { copyPublicDir: false },
  base: './',
  server: { strictPort: true },
  test: { environment: 'node', include: ['src/**/*.test.ts'] },
} as never);
