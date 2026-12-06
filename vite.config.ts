import { defineConfig } from 'vite'

export default defineConfig({
  clearScreen: false,
  optimizeDeps: { entries: ['index.html', 'quick-add.html'] },
  build: { rollupOptions: { input: { main: 'index.html', quickAdd: 'quick-add.html' } } },
  server: {
    host: '127.0.0.1',
    port: 1420,
    strictPort: true,
    watch: { ignored: ['**/src-tauri/**'] },
  },
})
