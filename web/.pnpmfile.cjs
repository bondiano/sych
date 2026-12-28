// TypeScript 7.x removes the legacy JS compiler API (`ts.factory`, `ts.createProgram`, `ts.sys`).
// Isolate packages that still import the TS 6 JS API onto TypeScript 6.0.3 while the project
// itself runs TypeScript 7.1 (`tsc --build --runExternalCode` with `@vue/content-mapper`).
const TS6_CONSUMERS = new Set([
  'vue',
  'openapi-typescript',
  'eslint-plugin-vue',
  'typescript-eslint',
  '@typescript-eslint/eslint-plugin',
  '@typescript-eslint/parser',
  '@typescript-eslint/project-service',
  '@typescript-eslint/tsconfig-utils',
  '@typescript-eslint/type-utils',
  '@typescript-eslint/typescript-estree',
  '@typescript-eslint/utils',
])

module.exports = {
  hooks: {
    readPackage(pkg) {
      if (TS6_CONSUMERS.has(pkg.name)) {
        if (pkg.peerDependencies?.typescript) {
          delete pkg.peerDependencies.typescript
        }
        pkg.dependencies = { ...pkg.dependencies, typescript: '6.0.3' }
      }
      return pkg
    },
  },
}
