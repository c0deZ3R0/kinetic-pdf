# Check MCP interoperability with the Python SDK

The opt-in `mcp_sdk` integration test starts its own loopback server and headless window. The SDK negotiates the protocol, discovers tools, inspects the window and reads preferences. It never connects to an existing window. No Python runtime or HTTP client dependency is added to the shipped application.

From the repository root on Windows (PowerShell):

```powershell
uv venv --python 3.12 target/mcp-client-env
uv pip install --python target/mcp-client-env/Scripts/python.exe mcp==1.26.0
$env:KINETIC_MCP_TEST_PYTHON = (Resolve-Path target/mcp-client-env/Scripts/python.exe).Path
$env:CARGO_TARGET_DIR = 'target/work'
cargo test --locked --test mcp_sdk -- --ignored
```
