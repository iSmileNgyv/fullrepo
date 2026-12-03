from . import util
from .util import work as run
import sample.util as tools
from .models import *
# import ignored
text = """from hidden import name
"""

class Runner(Base):
    async def go(
        self, value: Model
    ):
        run()
        util.work()
        tools.work()
        obj.work()
        duplicate()
        getattr(obj, "work")()
        importlib.import_module(value)
        __import__(value)
