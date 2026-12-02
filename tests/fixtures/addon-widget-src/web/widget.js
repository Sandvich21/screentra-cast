// Hello-world widget: shows the configured name and a greeting fetched by the host.
(function () {
  'use strict';
  var hello = document.getElementById('hello');
  var greeting = document.getElementById('greeting');
  var name = 'world';
  function show(text) { hello.textContent = text; }
  ScreentraWidget.onInit(function (init) {
    name = (init.props && init.props.name) || name;
    show('Hello, ' + name + '!');
    ScreentraWidget.log('info', 'initialised');
    ScreentraWidget.subscribe('greeting', { name: name }, 60, function (result) {
      greeting.textContent = (result.payload && result.payload.message) || '';
    });
  });
  ScreentraWidget.onProps(function (props) { name = props.name || name; show('Hello, ' + name + '!'); });
  ScreentraWidget.onKill(function () { show(''); });
  ScreentraWidget.start();
})();
