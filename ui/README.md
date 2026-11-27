# uicheck: the dashboard toolchain (Doc 14)

A scaffold, not the dashboard. It checks that the front-end versions in Doc 2 install, type-check, build and test
together, and that the TypeScript types generated from the Rust API types catch a renamed field.

Needs Node.js 22.22 or later (React Router 8.5.3 asks for it; Vitest 5.1.2 accepts 22.12+, 24 and 26+).

```
npm ci
npm run typecheck   # TypeScript 7.0.2
npm run build       # Vite 8.3.8, writes dist/
npm run watch       # rebuilds dist/ on every save
npm test            # Vitest 5.1.2 with MSW 3.0.8
python3 mutate_ui.py   # 4 planted bugs, each must make the type check or the tests fail
```

`src/api/types.gen.ts` is the file ts-rs 12.0.1 wrote from the `apicheck` spike's types, with
`TS_RS_EXPORT_DIR` pointing at `ui/src/api` (Doc 14, 14.6). MSW 3 renamed the unhandled-request option to
`onUnhandledFrame`; the MSW 2 name `onUnhandledRequest` is a type error.
