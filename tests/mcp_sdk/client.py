# MCP interoperability probe using the official Python SDK, not a hand-written RPC client.
# PATH: tests/mcp_sdk/client.py
# CONSUMED BY: tests/mcp_sdk.rs (URL and bearer supplied on stdin for this test only)
import asyncio

from mcp import ClientSession
from mcp.client.streamable_http import streamablehttp_client


async def check(url: str, token: str) -> None:
    async with streamablehttp_client(url, headers={"Authorization": f"Bearer {token}"}) as (read, write, _):
        async with ClientSession(read, write) as session:
            info = await session.initialize()
            assert info.capabilities.tools is not None
            tools = {tool.name for tool in (await session.list_tools()).tools}
            assert {"kinetic_inspect", "kinetic_read_workspace"} <= tools
            inspected = await session.call_tool("kinetic_inspect", {})
            assert not inspected.isError and inspected.structuredContent is not None
            prefs = await session.call_tool("kinetic_read_workspace", {"request": {"operation": "preferences"}})
            assert not prefs.isError and prefs.structuredContent["data"]["value"]["result"] == "preferences"


if __name__ == "__main__":
    asyncio.run(check(input(), input()))
