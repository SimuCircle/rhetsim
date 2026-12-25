#!/usr/bin/env python3
"""Minimal RHEX external adapter used by process conformance tests."""

import json
import os
import socket
import struct
import sys

MAGIC = b"RHEX"
HEADER = struct.Struct(">4sBBHII")
MAX_FRAME_PAYLOAD = 1024 * 1024
MAX_MEM = 256 * 1024
MAX_WRITE = 64 * 1024 * 1024

ALLOWED = {
    "hello": {
        "op", "time_ns", "protocol_version", "boundary_id", "adapter",
        "capabilities", "windows", "irqs", "epoch", "event_results",
    },
    "mem_read": {"op", "time_ns", "window", "offset", "len", "event_results"},
    "mem_write": {"op", "time_ns", "window", "offset", "len", "data", "event_results"},
    "mem_write_begin": {
        "op", "time_ns", "window", "offset", "len", "write_id", "event_results",
    },
    "mem_write_chunk": {
        "op", "time_ns", "write_id", "chunk_offset", "data", "event_results",
    },
    "mem_write_commit": {"op", "time_ns", "write_id", "event_results"},
    "mem_write_abort": {"op", "time_ns", "write_id", "event_results"},
    "mem_atomic": {
        "op", "time_ns", "window", "offset", "access_size", "atomic_op",
        "src", "expected", "new_value", "event_results",
    },
    "sync": {"op", "time_ns", "event_results"},
    "quiesce": {"op", "time_ns", "event_results"},
    "reset": {"op", "time_ns", "epoch", "event_results"},
    "shutdown": {"op", "time_ns", "event_results"},
}


def read_exact(read, n):
    chunks = []
    while n > 0:
        chunk = read(n)
        if not chunk:
            return None
        chunks.append(chunk)
        n -= len(chunk)
    return b"".join(chunks)


def write_frame(write, request_id, response):
    body = json.dumps(response, separators=(",", ":")).encode()
    write(HEADER.pack(MAGIC, 1, 2, 0, request_id, len(body)) + body)


def decode_hex(text):
    if not isinstance(text, str) or len(text) % 2 != 0:
        raise ValueError("invalid hex")
    value = bytes.fromhex(text)
    if value.hex() != text:
        raise ValueError("hex must be lowercase")
    return value


def reject_duplicate_keys(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("duplicate key %r" % (key,))
        result[key] = value
    return result


class Adapter:
    def __init__(self):
        self.handshaken = False
        self.epoch = 0
        self.windows = {}
        self.memory = {}
        self.pending = {}
        self.pending_events = []
        self.next_event_id = 1

    def error(self, status, detail=None):
        response = {"status": status}
        if detail is not None:
            response["detail"] = detail
        return response

    def schedule_events(self, irqs):
        if not irqs:
            return []
        irq = irqs[0]
        if irq.get("kind", "level") == "edge":
            actions = ("pulse", "pulse")
        else:
            actions = ("raise", "lower")
        return [
            {"time_ns": 150, "irq_id": irq["id"], "action": actions[0]},
            {"time_ns": 200, "irq_id": irq["id"], "action": actions[1]},
        ]

    def take_events(self, time_ns):
        events = []
        while self.pending_events and self.pending_events[0]["time_ns"] <= time_ns:
            item = self.pending_events.pop(0)
            events.append(
                {
                    "kind": "irq",
                    "id": self.next_event_id,
                    "time_ns": item["time_ns"],
                    "seq": len(events),
                    "irq_id": item["irq_id"],
                    "action": item["action"],
                }
            )
            self.next_event_id += 1
        next_event_ns = (
            self.pending_events[0]["time_ns"] if self.pending_events else None
        )
        return events, next_event_ns

    def dispatch(self, request):
        op = request.get("op")
        if op not in ALLOWED or set(request) - ALLOWED[op]:
            return self.error("protocol_error", "unknown op or field")
        if op == "hello":
            if request.get("protocol_version") != 1:
                return self.error("protocol_error", "unsupported protocol_version")
            self.handshaken = True
            self.epoch = request.get("epoch", 0)
            self.windows = {}
            self.memory = {}
            self.pending = {}
            self.next_event_id = 1
            if self.epoch == 0:
                self.pending_events = self.schedule_events(request.get("irqs", []))
            else:
                self.pending_events = []
            for window in request.get("windows", []):
                window_id = window["id"]
                self.windows[window_id] = {
                    "size": window["size"],
                    "side": window["side"],
                }
                if window["side"] == "a":
                    self.memory[window_id] = bytearray(window["size"])
            return {
                "status": "ok",
                "protocol_version": 1,
                "adapter_name": "mock-adapter",
                "adapter_version": "1.0",
            }
        if not self.handshaken:
            return self.error("protocol_error", "adapter is not handshaken")
        if op == "sync":
            events, next_event_ns = self.take_events(request.get("time_ns", 0))
            response = {"status": "ok"}
            if events:
                response["events"] = events
            if next_event_ns is not None:
                response["next_event_ns"] = next_event_ns
            return response
        if op == "quiesce":
            return {"status": "ok"}
        if op == "reset":
            self.epoch = request.get("epoch", self.epoch)
            self.pending = {}
            self.pending_events = []
            return {"status": "ok"}
        if op == "shutdown":
            return {"status": "ok"}
        if op == "mem_read":
            window = request["window"]
            offset = request["offset"]
            length = request["len"]
            if window not in self.memory or length > MAX_MEM:
                return self.error("unmapped", "window is not mapped")
            if offset + length > len(self.memory[window]):
                return self.error("unmapped", "read is out of range")
            data = self.memory[window][offset:offset + length]
            return {"status": "ok", "data": data.hex()}
        if op == "mem_write":
            window = request["window"]
            offset = request["offset"]
            length = request["len"]
            if length > MAX_MEM:
                return self.error("protocol_error", "write too large")
            try:
                data = decode_hex(request["data"])
            except ValueError as error:
                return self.error("protocol_error", str(error))
            if len(data) != length:
                return self.error("protocol_error", "write length mismatch")
            if window not in self.memory:
                return self.error("unmapped", "window is not mapped")
            if offset + length > len(self.memory[window]):
                return self.error("unmapped", "write is out of range")
            self.memory[window][offset:offset + length] = data
            return {"status": "ok"}
        if op == "mem_write_begin":
            write_id = request["write_id"]
            window = request["window"]
            offset = request["offset"]
            length = request["len"]
            if write_id in self.pending:
                return self.error("invalid_state", "write_id is already active")
            if length > MAX_WRITE:
                return self.error("protocol_error", "write too large")
            if window not in self.memory:
                return self.error("unmapped", "window is not mapped")
            if offset + length > len(self.memory[window]):
                return self.error("unmapped", "write is out of range")
            self.pending[write_id] = {
                "window": window,
                "offset": offset,
                "len": length,
                "chunks": {},
            }
            return {"status": "ok"}
        if op == "mem_write_chunk":
            write_id = request["write_id"]
            if write_id not in self.pending:
                return self.error("invalid_state", "unknown write_id")
            try:
                data = decode_hex(request["data"])
            except ValueError as error:
                return self.error("protocol_error", str(error))
            pending = self.pending[write_id]
            start = request["chunk_offset"]
            end = start + len(data)
            if len(data) > MAX_MEM or end > pending["len"]:
                return self.error("protocol_error", "chunk is out of range")
            for other_start, other in pending["chunks"].items():
                if start < other_start + len(other) and other_start < end:
                    return self.error("protocol_error", "chunk overlaps")
            pending["chunks"][start] = data
            return {"status": "ok"}
        if op == "mem_write_commit":
            write_id = request["write_id"]
            if write_id not in self.pending:
                return self.error("invalid_state", "unknown write_id")
            pending = self.pending[write_id]
            cursor = 0
            for start, data in sorted(pending["chunks"].items()):
                if start != cursor:
                    return self.error("protocol_error", "chunks do not cover range")
                cursor += len(data)
            if cursor != pending["len"]:
                return self.error("protocol_error", "chunks do not cover range")
            memory = self.memory[pending["window"]]
            for start, data in pending["chunks"].items():
                memory[pending["offset"] + start:pending["offset"] + start + len(data)] = data
            del self.pending[write_id]
            return {"status": "ok"}
        if op == "mem_write_abort":
            write_id = request["write_id"]
            if write_id not in self.pending:
                return self.error("invalid_state", "unknown write_id")
            del self.pending[write_id]
            return {"status": "ok"}
        if op == "mem_atomic":
            window = request["window"]
            offset = request["offset"]
            size = request["access_size"]
            if size not in (1, 2, 4, 8):
                return self.error("protocol_error", "invalid access_size")
            if window not in self.memory:
                return self.error("unmapped", "window is not mapped")
            if offset + size > len(self.memory[window]):
                return self.error("unmapped", "atomic is out of range")
            memory = self.memory[window]
            old = int.from_bytes(memory[offset:offset + size], "little")
            mask = (1 << (size * 8)) - 1
            atomic_op = request["atomic_op"]
            if atomic_op == "cas":
                expected = request.get("expected", 0) & mask
                new_value = request.get("new_value", 0) & mask
                new = new_value if old == expected else old
            else:
                src = request.get("src", 0) & mask
                if atomic_op == "swap":
                    new = src
                elif atomic_op == "add":
                    new = (old + src) & mask
                elif atomic_op == "xor":
                    new = old ^ src
                elif atomic_op == "and":
                    new = old & src
                elif atomic_op == "or":
                    new = old | src
                elif atomic_op == "minu":
                    new = min(old, src)
                elif atomic_op == "maxu":
                    new = max(old, src)
                else:
                    return self.error("not_supported", "atomic op unsupported")
            memory[offset:offset + size] = (new & mask).to_bytes(size, "little")
            return {"status": "ok", "old": old}
        return self.error("not_supported", "op unsupported")


def serve(read, write, flush):
    adapter = Adapter()
    while True:
        header = read_exact(read, HEADER.size)
        if header is None:
            return
        magic, version, frame_type, flags, request_id, payload_len = HEADER.unpack(header)
        if (
            magic != MAGIC
            or version != 1
            or frame_type != 1
            or flags != 0
            or payload_len > MAX_FRAME_PAYLOAD
        ):
            detail = "invalid frame header"
            if payload_len > MAX_FRAME_PAYLOAD:
                detail = "frame payload length exceeds limit"
            elif read_exact(read, payload_len) is None:
                return
            write_frame(write, request_id, adapter.error("protocol_error", detail))
            flush()
            return
        payload = read_exact(read, payload_len)
        if payload is None:
            return
        try:
            request = json.loads(
                payload.decode(), object_pairs_hook=reject_duplicate_keys
            )
            if not isinstance(request, dict):
                raise ValueError("request must be an object")
        except (ValueError, UnicodeDecodeError) as error:
            write_frame(write, request_id, adapter.error("protocol_error", str(error)))
            flush()
            continue
        response = adapter.dispatch(request)
        write_frame(write, request_id, response)
        flush()
        if request.get("op") == "shutdown":
            return


def main():
    mode = sys.argv[1] if len(sys.argv) > 1 else "stdio"
    if mode == "unix":
        path = sys.argv[2]
        try:
            os.unlink(path)
        except FileNotFoundError:
            pass
        server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        server.bind(path)
        server.listen(1)
        connection, _ = server.accept()
        try:
            serve(connection.recv, connection.sendall, lambda: None)
        finally:
            connection.close()
            server.close()
            try:
                os.unlink(path)
            except FileNotFoundError:
                pass
        return
    serve(
        sys.stdin.buffer.read,
        sys.stdout.buffer.write,
        sys.stdout.buffer.flush,
    )


if __name__ == "__main__":
    main()
