// 保留原有的图标生成入口。
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

execFileSync('python', [fileURLToPath(new URL('./make-icon.py', import.meta.url))], {
  stdio: 'inherit',
});
