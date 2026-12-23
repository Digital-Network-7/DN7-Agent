"""A closed TCP connection must not prevent the next local standby check."""

import errno
import socket
import unittest

from e2e import LOOPBACK, unused_port


class FixturePorts(unittest.TestCase):
    def listener(self):
        server = socket.socket()
        self.addCleanup(server.close)
        server.settimeout(3)
        server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        server.bind((LOOPBACK, 0))
        server.listen(1)
        return server

    def test_busy_port_still_refused(self):
        live = self.listener()
        with self.assertRaises(OSError) as failed:
            unused_port(live.getsockname()[1])
        self.assertEqual(failed.exception.errno, errno.EADDRINUSE)
        with socket.create_connection(live.getsockname(), timeout=3) as client:
            with live.accept()[0] as accepted:
                accepted.settimeout(3)
                client.sendall(b"r")
                self.assertEqual(accepted.recv(1), b"r")

    def test_completed_connection_does_not_block_a_new_listener(self):
        live = self.listener()
        addr = live.getsockname()
        with socket.create_connection(addr, timeout=3) as client:
            with live.accept()[0] as accepted:
                # The accepted endpoint closes first and enters TIME_WAIT.
                accepted.settimeout(3)
                accepted.shutdown(socket.SHUT_WR)
                self.assertEqual(client.recv(1), b"")
                client.shutdown(socket.SHUT_WR)
                self.assertEqual(accepted.recv(1), b"")
        live.close()
        self.assertEqual(unused_port(addr[1]), addr[1])

    def test_ephemeral_selection_uses_the_os(self):
        self.assertGreater(unused_port(), 0)


if __name__ == "__main__":
    unittest.main()
