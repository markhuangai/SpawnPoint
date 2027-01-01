const http = require('node:http');
const { DatabaseSync } = require('node:sqlite');
const db = new DatabaseSync('/tmp/shop.sqlite');
db.exec('CREATE TABLE IF NOT EXISTS cart(count INTEGER); DELETE FROM cart; INSERT INTO cart VALUES (0)');
http.createServer((req, res) => {
  if (req.method === 'POST') {
    if (req.url === '/reject') {
      res.writeHead(409).end('Rejected');
      return;
    }
    db.exec('UPDATE cart SET count=count+1');
    res.end(String(db.prepare('SELECT count FROM cart').get().count));
    return;
  }
  res.setHeader('Content-Type', 'text/html');
  res.end(`<button>Add</button><button>Reject</button><output>0</output><p></p>
    <script>
      for (const button of document.querySelectorAll('button')) {
        button.onclick = async () => {
          const response = await fetch('/' + button.textContent.toLowerCase(), {method:'POST'});
          if (response.ok) document.querySelector('output').textContent = '0';
          document.querySelector('p').textContent = response.ok ? 'Added' : 'Rejected';
        };
      }
    </script>`);
}).listen(3000, '127.0.0.1');
