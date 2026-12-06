// ============================================================================
// dhv-ts/src/types/optional-runtime-deps.d.ts —— 可选运行时依赖的模块声明
// ============================================================================
// dhv-ts 的约定是「零第三方依赖」：LLM 网关 SDK（z-ai-web-dev-sdk）不进
// package.json，由使用者在需要真实模型车道时自行安装；未安装时运行期走网关
// （DHV_LLM_GATEWAY）或剧本车道（见 host.ts 的懒加载 import）。
//
// 严格类型检查（tsc --noEmit）需要对动态 import 的模块名有声明，这里只给出
// `any` 形态的模块声明 —— 调用点本就按 `any` 使用 SDK（其自身不带类型）。
declare module 'z-ai-web-dev-sdk';
