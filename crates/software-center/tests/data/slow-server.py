"""Serves the directory given to it, large files slowly: a download is to be
cancelled in the middle. Prints its port."""

import functools
import http.server
import sys
import time


class Slow(http.server.SimpleHTTPRequestHandler):
    """Sends a megabyte at a time."""

    def copyfile(self, source, outputfile):
        while piece := source.read(1 << 20):
            outputfile.write(piece)
            if len(piece) == 1 << 20:
                time.sleep(0.15)

    def log_message(self, *args):
        pass


handler = functools.partial(Slow, directory=sys.argv[1])
server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
print(server.server_address[1], flush=True)
server.serve_forever()
