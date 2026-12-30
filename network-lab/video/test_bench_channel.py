import asyncio
import unittest

from multihost.bench_channel import Channel, ChannelError


class ChannelTests(unittest.IsolatedAsyncioTestCase):
    async def test_requests_replies_notifications_and_errors(self):
        server_channel = {}

        async def serve(reader, writer):
            channel = await Channel(reader, writer).start()
            channel.on("double", lambda msg: {"value": msg["value"] * 2})  # sync handler
            channel.on("fail", lambda msg: {"x": 1 / 0})
            channel.on("note", lambda msg: None)
            server_channel["c"] = channel
            await channel.closed.wait()

        server = await asyncio.start_server(serve, "127.0.0.1", 0)
        reader, writer = await asyncio.open_connection("127.0.0.1", server.sockets[0].getsockname()[1])
        client = await Channel(reader, writer).start()
        try:
            reply = await client.request("double", value=21)
            self.assertEqual(reply["value"], 42)
            with self.assertRaises(ChannelError):
                await client.request("fail")
            with self.assertRaises(ChannelError):
                await client.request("missing")
            await client.send(op="note")
            await asyncio.sleep(0.01)
            self.assertFalse(client.closed.is_set())
        finally:
            writer.close()
            await asyncio.sleep(0.01)
            self.assertTrue(client.closed.is_set())
            server.close()

    async def test_request_fails_when_the_channel_closes(self):
        server = await asyncio.start_server(lambda r, w: w.close(), "127.0.0.1", 0)
        reader, writer = await asyncio.open_connection("127.0.0.1", server.sockets[0].getsockname()[1])
        client = await Channel(reader, writer).start()
        with self.assertRaises(ConnectionError):
            await client.request("double", value=1)
        server.close()

    async def test_handler_may_request_on_the_same_channel(self):
        """The viewer's hello waits for an offer that comes back over this connection."""
        server_side = {}

        async def serve(reader, writer):
            channel = await Channel(reader, writer).start()

            async def outer(msg):
                reply = await channel.request("ask-back", timeout=2)
                return {"value": reply["value"] + 1}

            channel.on("outer", outer)
            server_side["c"] = channel
            await channel.closed.wait()

        server = await asyncio.start_server(serve, "127.0.0.1", 0)
        reader, writer = await asyncio.open_connection("127.0.0.1", server.sockets[0].getsockname()[1])
        client = await Channel(reader, writer).start()
        client.on("ask-back", lambda msg: {"value": 41})
        try:
            reply = await client.request("outer", timeout=5)
            self.assertEqual(reply["value"], 42)
        finally:
            writer.close()
            server.close()


if __name__ == "__main__":
    unittest.main()
