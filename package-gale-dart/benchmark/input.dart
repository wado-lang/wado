// An inventory service, written to exercise the grammar rather than to run:
// classes, mixins, extensions, records, patterns, async code and strings.

library inventory;

import 'dart:async';
import 'dart:collection' show LinkedHashMap;
import 'dart:convert' as convert;

typedef Json = Map<String, Object?>;
typedef Predicate<T> = bool Function(T value);

enum Unit {
  piece('pc'),
  kilogram('kg'),
  litre('l');

  const Unit(this.symbol);

  final String symbol;

  static Unit parse(String text) => values.firstWhere(
        (u) => u.symbol == text,
        orElse: () => throw FormatException('unknown unit: $text'),
      );
}

sealed class Event {
  const Event(this.at);
  final DateTime at;
}

final class Received extends Event {
  const Received(super.at, this.sku, this.quantity);
  final String sku;
  final int quantity;
}

final class Shipped extends Event {
  const Shipped(super.at, this.sku, this.quantity, {this.carrier});
  final String sku;
  final int quantity;
  final String? carrier;
}

final class Adjusted extends Event {
  Adjusted(DateTime at, this.sku, this.delta, [this.reason = 'count'])
      : assert(delta != 0),
        super(at);
  final String sku;
  final int delta;
  final String reason;
}

mixin Logging {
  final _lines = <String>[];
  static const prefix = '[inventory]';

  void log(String message) => _lines.add('$prefix ${DateTime.now()}: $message');

  List<String> get lines => List.unmodifiable(_lines);
}

abstract interface class Store<K, V> {
  V? operator [](K key);
  void operator []=(K key, V value);
  Iterable<K> get keys;
}

class Item {
  Item({required this.sku, required this.name, this.unit = Unit.piece, this.price = 0.0});

  factory Item.fromJson(Json json) {
    return switch (json) {
      {'sku': String sku, 'name': String name, 'unit': String unit, 'price': num price} =>
        Item(sku: sku, name: name, unit: Unit.parse(unit), price: price.toDouble()),
      {'sku': String sku, 'name': String name} => Item(sku: sku, name: name),
      _ => throw FormatException('bad item: $json'),
    };
  }

  final String sku;
  final String name;
  final Unit unit;
  double price;
  late final String label = '$name (${unit.symbol})';

  Json toJson() => {'sku': sku, 'name': name, 'unit': unit.symbol, 'price': price};

  @override
  bool operator ==(Object other) => other is Item && other.sku == sku;

  @override
  int get hashCode => sku.hashCode;

  @override
  String toString() => 'Item($sku, "$name", ${price.toStringAsFixed(2)})';
}

class Inventory with Logging implements Store<String, int> {
  final _items = LinkedHashMap<String, Item>();
  final _stock = <String, int>{};
  final _controller = StreamController<Event>.broadcast();
  var _version = 0;

  Stream<Event> get events => _controller.stream;
  int get version => _version;

  @override
  int? operator [](String sku) => _stock[sku];

  @override
  void operator []=(String sku, int quantity) {
    if (quantity < 0) {
      throw RangeError.value(quantity, 'quantity', 'must not be negative');
    }
    _stock[sku] = quantity;
    _version++;
  }

  @override
  Iterable<String> get keys => _stock.keys;

  void register(Item item) {
    _items.putIfAbsent(item.sku, () => item);
    _stock[item.sku] ??= 0;
    log('registered ${item.label}');
  }

  void apply(Event event) {
    final (sku, delta) = switch (event) {
      Received(:final sku, :final quantity) => (sku, quantity),
      Shipped(:final sku, :final quantity) => (sku, -quantity),
      Adjusted(:final sku, :final delta) => (sku, delta),
    };
    final current = this[sku] ?? 0;
    if (current + delta < 0) {
      log('rejected $event: only $current of $sku left');
      return;
    }
    this[sku] = current + delta;
    _controller.add(event);
  }

  Iterable<Item> where(Predicate<Item> test) sync* {
    for (final item in _items.values) {
      if (test(item)) yield item;
    }
  }

  ({int count, double value}) totals() {
    var count = 0;
    var value = 0.0;
    for (final MapEntry(:key, value: quantity) in _stock.entries) {
      count += quantity;
      value += quantity * (_items[key]?.price ?? 0);
    }
    return (count: count, value: value);
  }

  Future<void> replay(Stream<Event> source, {Duration? delay}) async {
    await for (final event in source) {
      if (delay != null) await Future<void>.delayed(delay);
      apply(event);
    }
  }

  Future<List<Item>> load(Future<String> Function(String path) read, List<String> paths) async {
    final texts = await Future.wait([for (final p in paths) read(p)]);
    final items = <Item>[];
    for (var i = 0; i < texts.length; i++) {
      try {
        final decoded = convert.jsonDecode(texts[i]);
        if (decoded case List<Object?> list) {
          items.addAll(list.whereType<Json>().map(Item.fromJson));
        } else if (decoded case {'items': List<Object?> list}) {
          items.addAll([...list.whereType<Json>().map(Item.fromJson)]);
        }
      } on FormatException catch (e, stack) {
        log('skipping ${paths[i]}: ${e.message}\n$stack');
      } finally {
        _version++;
      }
    }
    items.forEach(register);
    return items;
  }

  Future<void> close() => _controller.close();
}

extension ItemSorting on Iterable<Item> {
  List<Item> byPrice({bool descending = false}) {
    final sorted = toList()..sort((a, b) => a.price.compareTo(b.price));
    return descending ? sorted.reversed.toList() : sorted;
  }

  Map<Unit, List<Item>> byUnit() {
    final groups = <Unit, List<Item>>{};
    for (final item in this) {
      (groups[item.unit] ??= []).add(item);
    }
    return groups;
  }
}

extension type const Sku(String value) {
  bool get isValid => value.length == 8 && int.tryParse(value.substring(2)) != null;
}

String describe(Object? value) => switch (value) {
      null => 'nothing',
      int n when n < 0 => 'a debt of ${-n}',
      int() || double() => 'the number $value',
      String s when s.isEmpty => 'an empty string',
      String(:final length) => 'a string of $length characters',
      [] => 'an empty list',
      [var first, ...var rest] => 'a list starting with ${describe(first)} and ${rest.length} more',
      (int a, int b) => 'a pair summing to ${a + b}',
      _ => 'something else: ${value.runtimeType}',
    };

const multiline = '''
Report
  generated by ${'inventory'}
''';

final raw = r'C:\inventory\$data';

Future<int> main(List<String> args) async {
  final inventory = Inventory();
  final subscription = inventory.events.listen((event) {
    print('event at ${event.at.toIso8601String()}');
  });

  inventory
    ..register(Item(sku: 'AB000001', name: 'Bolt', price: 0.25))
    ..register(Item(sku: 'AB000002', name: 'Oil', unit: Unit.litre, price: 7.5))
    ..register(Item(sku: 'AB000003', name: 'Flour', unit: Unit.kilogram, price: 1.2));

  final now = DateTime.now();
  final events = <Event>[
    Received(now, 'AB000001', 500),
    Received(now, 'AB000002', 40),
    Shipped(now, 'AB000001', 120, carrier: 'post'),
    Adjusted(now, 'AB000002', -2, 'spill'),
  ];
  await inventory.replay(Stream.fromIterable(events));

  final (:count, :value) = inventory.totals();
  print('$count units worth ${value.toStringAsFixed(2)}');
  for (final MapEntry(key: unit, value: items) in inventory.where((i) => i.price > 1).byUnit().entries) {
    print('${unit.name}: ${items.map((i) => i.name).join(', ')}');
  }
  print(describe([1, 2, 3]));
  print(describe((2, 3)));
  print(const Sku('AB000001').isValid ? 'valid' : 'invalid');
  assert(multiline.isNotEmpty && raw.contains(r'$'), 'constants are set');

  await subscription.cancel();
  await inventory.close();
  return args.isEmpty ? 0 : 1;
}
