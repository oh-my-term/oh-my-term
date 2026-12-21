# 前端测试运行环境

`package.json` / `package-lock.json` 是集成视图使用的完整 npm 运行环境：包含产品构建所需依赖和 Vitest。集成脚本会校验产品依赖声明、锁定版本和完整性散列，防止测试环境悄悄使用另一版构建依赖。

产品 `web/package.json` 或锁文件改变时，同步此处配置并更新锁文件；保留 Vitest 和测试 scripts。通过命名集成视图运行 `make test-r1`，不要向产品仓补回独立测试文件。
