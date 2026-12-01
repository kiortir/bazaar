// Сборка консоли (спека У4, раздел 6): фиксированные имена файлов, выкладка
// в assets/admin для встраивания в бинарь link-service (include_str!).
import { defineConfig } from 'vite'
import vue from '@vitejs/plugin-vue'

export default defineConfig({
  base: '/admin/',
  plugins: [vue()],
  build: {
    outDir: '../assets/admin',
    emptyOutDir: true,
    assetsDir: '',
    rollupOptions: {
      output: {
        entryFileNames: 'admin.js',
        chunkFileNames: 'admin.js',
        assetFileNames: 'admin.[ext]',
      },
    },
  },
})
