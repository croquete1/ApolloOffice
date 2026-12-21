"""Read OpenCode's actual verbose metadata; never infer pricing from model names."""
import json,pathlib,subprocess,time,os,tempfile
from opencode_bridge import CATALOG,allowed_models,catalog_json_options,model_identity
from launch import STATE

def parse_models(text):
 decoder = json.JSONDecoder(**catalog_json_options())
 rows = []
 cursor = 0
 while cursor < len(text):
  while cursor < len(text) and text[cursor].isspace():
   cursor += 1
  if cursor == len(text):
   break
  end = text.find('\n', cursor)
  if end < 0:
   raise ValueError('Incomplete model metadata record')
  header = text[cursor:end].strip()
  cursor = end + 1
  while cursor < len(text) and text[cursor].isspace():
   cursor += 1
  if not text.startswith('{', cursor):
   raise ValueError('Incomplete model metadata record')
  # Decode in place so each record only scans its own portion of stdout.
  try:
   value, cursor = decoder.raw_decode(text, cursor)
  except RecursionError as exc:
   raise ValueError('Free-model catalog nesting too deep') from exc
  end = text.find('\n', cursor)
  if end < 0:
   end = len(text)
  if text[cursor:end].strip():
   raise ValueError('Unexpected text after model metadata')
  cursor = end + 1
  full_id = model_identity(value)
  if header != full_id:
   raise ValueError('Model metadata identity does not match CLI header')
  value['full_id'] = full_id
  rows.append(value)
 if not rows:raise ValueError('No model metadata returned')
 return rows

def main():
 launcher=str(pathlib.Path(__file__).with_name('launch.py'))
 output=subprocess.run([launcher,'models','opencode','--verbose','--refresh'],check=True,capture_output=True,text=True,timeout=90)
 rows=parse_models(output.stdout);CATALOG.parent.mkdir(parents=True,exist_ok=True,mode=0o700)
 fd,name=tempfile.mkstemp(prefix='.catalog-',dir=CATALOG.parent)
 try:
  with os.fdopen(fd,'w') as f:json.dump({'updated_at':time.time(),'models':rows},f);f.flush();os.fsync(f.fileno())
  free=allowed_models(pathlib.Path(name))
  if not free:raise ValueError('No active zero-price models in returned metadata')
  os.replace(name,CATALOG)
  print(json.dumps({'free_models':sorted(free),'catalog':str(CATALOG)}))
 finally:
  pathlib.Path(name).unlink(missing_ok=True)
if __name__=='__main__':main()
